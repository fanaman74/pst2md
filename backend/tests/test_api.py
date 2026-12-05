from __future__ import annotations

import hashlib
from pathlib import Path

import pytest
from fastapi.testclient import TestClient

from backend.app.config import Settings
from backend.app.db import connect, init_db
from backend.app.utils import iso_now


@pytest.fixture()
def api_client(settings: Settings, monkeypatch):
    import backend.app.jobs as jobs_module

    def fake_process_import(import_id, app_settings, broker, cancel_event):
        conn = connect(app_settings)
        try:
            now = iso_now()
            conn.execute(
                """
                UPDATE imports
                SET status='completed', stage='completed', finished_at=?, updated_at=?,
                    eta_seconds=0, total_messages=0, processed_messages=0
                WHERE id=?
                """,
                (now, now, import_id),
            )
        finally:
            conn.close()

    monkeypatch.setattr(jobs_module, "process_import", fake_process_import)
    from backend.app.main import create_app

    init_db(settings)
    app = create_app(settings)
    with TestClient(app) as client:
        yield client


def make_bytes(size: int) -> bytes:
    block = b"pst2md-local-archive-test-block\n"
    return (block * ((size // len(block)) + 1))[:size]


def test_overview_and_search_empty(api_client: TestClient) -> None:
    overview = api_client.get("/api/overview")
    assert overview.status_code == 200
    payload = overview.json()
    assert payload["stats"]["emails"] == 0
    assert payload["limits"]["chunk_size"] == 1024 * 1024
    assert "capabilities" in payload
    assert api_client.get("/api/search").status_code == 200
    assert api_client.get("/api/search").json()["total"] == 0
    assert api_client.get("/api/emails/999").status_code == 404
    assert api_client.get("/api/attachments/999/download").status_code == 404
    assert api_client.get("/api/uploads/not-a-valid-id").status_code == 404


def test_sqlite_wal_and_fts_tokenizer(api_client: TestClient, settings: Settings) -> None:
    conn = connect(settings)
    try:
        assert conn.execute("PRAGMA journal_mode").fetchone()[0].lower() == "wal"
        definitions = {
            row[0]: row[1]
            for row in conn.execute(
                "SELECT name, sql FROM sqlite_master WHERE name IN ('emails_fts','attachments_fts')"
            )
        }
    finally:
        conn.close()
    for sql in definitions.values():
        assert "porter unicode61" in " ".join(sql.split())


def test_resumable_upload_complete_and_idempotent(api_client: TestClient, settings: Settings) -> None:
    data = make_bytes(int(1.5 * 1024 * 1024))
    init = api_client.post(
        "/api/uploads/init", json={"filename": "mailbox.pst", "total_size": len(data)}
    )
    assert init.status_code == 201, init.text
    session = init.json()
    assert session["total_chunks"] == 2
    assert session["received_chunks"] == []
    assert session["resumed"] is False
    upload_id = session["upload_id"]

    resumed = api_client.post(
        "/api/uploads/init", json={"filename": "mailbox.pst", "total_size": len(data)}
    )
    assert resumed.status_code == 201
    assert resumed.json()["upload_id"] == upload_id
    assert resumed.json()["resumed"] is True

    first = api_client.put(
        f"/api/uploads/{upload_id}/chunks/0",
        content=data[: 1024 * 1024],
        headers={"Content-Type": "application/octet-stream"},
    )
    assert first.status_code == 200, first.text
    assert first.json()["received_chunks"] == [0]
    assert first.json()["next_missing"] == 1

    status_response = api_client.get(f"/api/uploads/{upload_id}")
    assert status_response.status_code == 200
    assert status_response.json()["missing_chunks"] == [1]
    assert status_response.json()["bytes_received"] == 1024 * 1024

    missing = api_client.post(f"/api/uploads/{upload_id}/complete")
    assert missing.status_code == 409
    detail = missing.json()["detail"]
    assert detail["missing_chunks"] == [1]

    second = api_client.put(
        f"/api/uploads/{upload_id}/chunks/1",
        content=data[1024 * 1024 :],
        headers={"Content-Type": "application/octet-stream"},
    )
    assert second.status_code == 200
    assert second.json()["missing_chunks"] == []

    completed = api_client.post(f"/api/uploads/{upload_id}/complete")
    assert completed.status_code == 200, completed.text
    result = completed.json()
    assert result["already_completed"] is False
    assert result["upload"]["status"] == "completed"
    import_job = result["import"]
    assert import_job["source_kind"] == "upload"
    assert import_job["source_size"] == len(data)
    source_path = Path(import_job["source_path"])
    assert source_path.is_file()
    assert source_path.read_bytes() == data
    assert import_job["sha256"] == hashlib.sha256(data).hexdigest()
    assert not (settings.uploads_dir / upload_id / "chunks").exists()

    repeated = api_client.post(f"/api/uploads/{upload_id}/complete")
    assert repeated.status_code == 200
    repeated_result = repeated.json()
    assert repeated_result["already_completed"] is True
    assert repeated_result["import"]["id"] == import_job["id"]

    final_status = api_client.get(f"/api/uploads/{upload_id}")
    assert final_status.status_code == 200
    assert final_status.json()["missing_chunks"] == []
    assert final_status.json()["bytes_received"] == len(data)


def test_chunk_length_validation_and_extension(api_client: TestClient) -> None:
    data = make_bytes(1024 * 1024 + 100)
    bad_extension = api_client.post(
        "/api/uploads/init", json={"filename": "virus.exe", "total_size": len(data)}
    )
    assert bad_extension.status_code == 400

    init = api_client.post(
        "/api/uploads/init", json={"filename": "short.pst", "total_size": len(data)}
    )
    assert init.status_code == 201
    upload_id = init.json()["upload_id"]
    short = api_client.put(f"/api/uploads/{upload_id}/chunks/0", content=b"too short")
    assert short.status_code == 400
    too_long = api_client.put(
        f"/api/uploads/{upload_id}/chunks/0", content=make_bytes(2 * 1024 * 1024)
    )
    assert too_long.status_code == 413


def test_local_path_import(api_client: TestClient, tmp_path: Path) -> None:
    source = tmp_path / "already-on-disk.pst"
    source.write_bytes(make_bytes(4096))
    response = api_client.post("/api/imports/local", json={"path": str(source)})
    assert response.status_code == 201, response.text
    job = response.json()["import"]
    assert job["source_kind"] == "local"
    assert job["source_size"] == 4096
    assert Path(job["source_path"]) == source.resolve()

    missing = api_client.post("/api/imports/local", json={"path": str(tmp_path / "missing.pst")})
    assert missing.status_code == 400
    wrong_suffix = tmp_path / "not-a-pst.txt"
    wrong_suffix.write_text("nope")
    rejected = api_client.post("/api/imports/local", json={"path": str(wrong_suffix)})
    assert rejected.status_code == 400


def test_static_frontend_served(api_client: TestClient) -> None:
    response = api_client.get("/")
    assert response.status_code == 200
    assert "text/html" in response.headers["content-type"]
    assert api_client.get("/api/does-not-exist").status_code == 404
