from __future__ import annotations

import asyncio
import logging
from contextlib import asynccontextmanager
from pathlib import Path

from fastapi import FastAPI, Request
from fastapi.middleware.cors import CORSMiddleware
from fastapi.responses import FileResponse, HTMLResponse, JSONResponse

from .api import router
from .config import Settings, get_settings
from .db import init_db
from .events import EventBroker
from .jobs import JobManager
from .uploads import UploadService

logger = logging.getLogger(__name__)

PROJECT_ROOT = Path(__file__).resolve().parents[2]
FRONTEND_DIST = PROJECT_ROOT / "frontend" / "dist"
SPA_INDEX = FRONTEND_DIST / "index.html"

_MISSING_UI = """<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>pst2md — frontend not built</title>
<style>
body{font:15px/1.6 ui-sans-serif,system-ui,sans-serif;background:#f5f2ea;color:#222820;display:grid;place-items:center;min-height:100vh;margin:0}
main{max-width:620px;padding:40px;background:#fffdf8;border:1px solid #ddd5c5;border-radius:18px;box-shadow:0 20px 60px rgba(45,35,20,.08)}
code{background:#f0ece2;padding:.12em .4em;border-radius:4px}
a{color:#1f5c4c}
</style></head><body><main>
<p style="letter-spacing:.14em;text-transform:uppercase;font-size:11px;color:#887d6a">pst2md</p>
<h1 style="font-family:Georgia,serif;font-weight:500;margin:.2em 0 .5em">The API is running. The reading room is not built yet.</h1>
<p>Build the React interface, then refresh:</p>
<p><code>cd frontend &amp;&amp; pnpm install &amp;&amp; pnpm build</code></p>
<p>API documentation is at <a href="/docs">/docs</a>.</p>
</main></body></html>"""


def create_app(settings: Settings | None = None) -> FastAPI:
    app_settings = settings or get_settings()

    @asynccontextmanager
    async def lifespan(app: FastAPI):
        app_settings.ensure_directories()
        init_db(app_settings)
        broker = EventBroker()
        broker.bind(asyncio.get_running_loop())
        upload_service = UploadService(app_settings)
        jobs = JobManager(app_settings, broker)
        app.state.settings = app_settings
        app.state.broker = broker
        app.state.upload_service = upload_service
        app.state.jobs = jobs
        await jobs.start()
        logger.info("pst2md started with data directory %s", app_settings.data_dir)
        try:
            yield
        finally:
            await jobs.stop()
            logger.info("pst2md stopped")

    app = FastAPI(
        title="pst2md",
        version="0.1.0",
        description="Local-first PST to Markdown knowledge base with SQLite FTS5.",
        lifespan=lifespan,
        # The largest legitimate request is a raw chunk. Keep headroom for
        # headers and reject oversized bodies at the HTTP layer.
        max_body_size=app_settings.chunk_size + 1024 * 1024,
    )
    if app_settings.cors_origin_list:
        app.add_middleware(
            CORSMiddleware,
            allow_origins=app_settings.cors_origin_list,
            allow_credentials=False,
            allow_methods=["GET", "POST", "PUT", "DELETE", "OPTIONS"],
            allow_headers=["Content-Type", "X-Chunk-Sha256"],
        )

    @app.middleware("http")
    async def security_headers(request: Request, call_next):
        response = await call_next(request)
        response.headers.setdefault("X-Content-Type-Options", "nosniff")
        response.headers.setdefault("Referrer-Policy", "no-referrer")
        response.headers.setdefault("X-Frame-Options", "SAMEORIGIN")
        return response

    app.include_router(router)

    @app.get("/{full_path:path}", include_in_schema=False)
    def frontend(full_path: str):
        if full_path.startswith("api/"):
            return JSONResponse({"detail": "Unknown API endpoint."}, status_code=404)
        if not SPA_INDEX.exists():
            return HTMLResponse(_MISSING_UI, status_code=200)
        candidate: Path | None = None
        if full_path:
            raw_candidate = (FRONTEND_DIST / full_path).resolve()
            try:
                raw_candidate.relative_to(FRONTEND_DIST.resolve())
            except ValueError:
                return HTMLResponse("Not found", status_code=404)
            if raw_candidate.is_file():
                candidate = raw_candidate
        if candidate is not None:
            cache = "public, max-age=31536000, immutable" if full_path.startswith("assets/") else "no-cache"
            return FileResponse(candidate, headers={"Cache-Control": cache})
        return FileResponse(SPA_INDEX, headers={"Cache-Control": "no-cache"})

    return app


app = create_app()


def main() -> None:
    import uvicorn

    settings = get_settings()
    uvicorn.run(
        "backend.app.main:app",
        host=settings.host,
        port=settings.port,
        reload=False,
    )


if __name__ == "__main__":
    main()
