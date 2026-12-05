import { useEffect, useState, type FormEvent } from "react";
import { FolderOpen } from "lucide-react";
import {
  cancelDatabaseMove,
  cancelStorageMove,
  fetchDatabaseLocation,
  pickFolder,
  requestDatabaseMove,
  requestStorageMove,
} from "../lib/api";
import type { DatabaseLocation } from "../types";

interface DatabaseLocationPanelProps {
  desktop?: boolean;
}

export function DatabaseLocationPanel({ desktop = false }: DatabaseLocationPanelProps) {
  const [location, setLocation] = useState<DatabaseLocation | null>(null);
  const [editingDb, setEditingDb] = useState(false);
  const [dbFolder, setDbFolder] = useState("");
  const [editingStorage, setEditingStorage] = useState(false);
  const [storageFolder, setStorageFolder] = useState("");
  const [busy, setBusy] = useState(false);
  const [dbError, setDbError] = useState<string | null>(null);
  const [storageError, setStorageError] = useState<string | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    fetchDatabaseLocation(controller.signal)
      .then(setLocation)
      .catch((reason: unknown) => {
        if (!controller.signal.aborted) {
          setDbError(reason instanceof Error ? reason.message : "Could not read the database location.");
        }
      });
    return () => controller.abort();
  }, []);

  async function runDb(action: () => Promise<DatabaseLocation>) {
    setBusy(true);
    setDbError(null);
    try {
      setLocation(await action());
      setEditingDb(false);
    } catch (reason) {
      setDbError(reason instanceof Error ? reason.message : "The request failed.");
    } finally {
      setBusy(false);
    }
  }

  async function runStorage(action: () => Promise<DatabaseLocation>) {
    setBusy(true);
    setStorageError(null);
    try {
      setLocation(await action());
      setEditingStorage(false);
    } catch (reason) {
      setStorageError(reason instanceof Error ? reason.message : "The request failed.");
    } finally {
      setBusy(false);
    }
  }

  async function browseDbFolder() {
    setDbError(null);
    try {
      const picked = await pickFolder("Choose a local folder for pst2md.db");
      if (picked) setDbFolder(picked);
    } catch (reason) {
      setDbError(reason instanceof Error ? reason.message : "Could not open folder picker.");
    }
  }

  async function browseStorageFolder() {
    setStorageError(null);
    try {
      const picked = await pickFolder("Choose a folder for attachments and exports");
      if (picked) setStorageFolder(picked);
    } catch (reason) {
      setStorageError(reason instanceof Error ? reason.message : "Could not open folder picker.");
    }
  }

  function submitDb(event: FormEvent) {
    event.preventDefault();
    void runDb(() => requestDatabaseMove(dbFolder));
  }

  function submitStorage(event: FormEvent) {
    event.preventDefault();
    void runStorage(() => requestStorageMove(storageFolder));
  }

  if (!location) {
    return dbError ? (
      <div className="db-location">
        <p role="alert">{dbError}</p>
      </div>
    ) : null;
  }

  return (
    <>
      <section className="db-location" aria-label="Database location">
        <div className="db-location-row">
          <div className="db-location-copy">
            <strong>Database location (local drive only)</strong>
            {location.path}
          </div>
          {!location.pinned && !location.pending_path && !editingDb ? (
            <button type="button" className="startup-recheck" onClick={() => setEditingDb(true)}>
              Move…
            </button>
          ) : null}
        </div>

        {location.pinned ? <p>Set by --db-path or PST2MD_DB_PATH; change it there.</p> : null}

        {location.pending_path ? (
          <div className="db-location-row">
            <p className="db-location-copy" role="status">
              Close and reopen pst2md to move it to {location.pending_path}. A progress window will
              show while the database is copied and verified.
            </p>
            <button
              type="button"
              className="startup-recheck"
              disabled={busy}
              onClick={() => void runDb(cancelDatabaseMove)}
            >
              Cancel move
            </button>
          </div>
        ) : editingDb ? (
          <form onSubmit={submitDb}>
            <div className="db-location-row">
              <input
                autoFocus
                aria-label="New database folder"
                placeholder="Folder on a local drive, e.g. D:\pst2md"
                value={dbFolder}
                onChange={(event) => setDbFolder(event.target.value)}
                spellCheck={false}
              />
              {desktop ? (
                <button
                  type="button"
                  className="startup-recheck"
                  disabled={busy}
                  onClick={() => void browseDbFolder()}
                  title="Browse for a local folder"
                >
                  <FolderOpen size={12} />
                  Browse…
                </button>
              ) : null}
              <button type="submit" className="startup-recheck" disabled={busy || !dbFolder.trim()}>
                Move on restart
              </button>
              <button
                type="button"
                className="startup-recheck"
                onClick={() => {
                  setEditingDb(false);
                  setDbError(null);
                }}
              >
                Cancel
              </button>
            </div>
            <p>
              Only the SQLite database moves; it must stay on a local drive. The old file is deleted
              once the copy passes an integrity check.
            </p>
          </form>
        ) : null}

        {dbError || location.last_error ? (
          <p role="alert">{dbError ?? location.last_error}</p>
        ) : null}
      </section>

      <section className="db-location" aria-label="File storage location">
        <div className="db-location-row">
          <div className="db-location-copy">
            <strong>
              File storage (attachments, exports &amp; uploads)
              {location.storage_custom ? <span className="db-location-badge">Separate folder</span> : null}
            </strong>
            {location.storage_path}
          </div>
          {!location.storage_pinned && !location.pending_storage_path && !editingStorage ? (
            <button
              type="button"
              className="startup-recheck"
              onClick={() => setEditingStorage(true)}
            >
              Move…
            </button>
          ) : null}
        </div>

        {location.storage_pinned ? (
          <p>Set by --storage-dir or PST2MD_STORAGE_DIR; change it there.</p>
        ) : null}

        {location.pending_storage_path ? (
          <div className="db-location-row">
            <p className="db-location-copy" role="status">
              Close and reopen pst2md to move attachments, exports, and uploads to{" "}
              {location.pending_storage_path}.
            </p>
            <button
              type="button"
              className="startup-recheck"
              disabled={busy}
              onClick={() => void runStorage(cancelStorageMove)}
            >
              Cancel move
            </button>
          </div>
        ) : editingStorage ? (
          <form onSubmit={submitStorage}>
            <div className="db-location-row">
              <input
                autoFocus
                aria-label="New file storage folder"
                placeholder="Local or network folder, e.g. Z:\pst2md-files"
                value={storageFolder}
                onChange={(event) => setStorageFolder(event.target.value)}
                spellCheck={false}
              />
              {desktop ? (
                <button
                  type="button"
                  className="startup-recheck"
                  disabled={busy}
                  onClick={() => void browseStorageFolder()}
                  title="Browse for a folder"
                >
                  <FolderOpen size={12} />
                  Browse…
                </button>
              ) : null}
              <button
                type="submit"
                className="startup-recheck"
                disabled={busy || !storageFolder.trim()}
              >
                Move on restart
              </button>
              <button
                type="button"
                className="startup-recheck"
                onClick={() => {
                  setEditingStorage(false);
                  setStorageError(null);
                }}
              >
                Cancel
              </button>
            </div>
            <p>
              Unlike the database, attachments, Markdown exports, and uploaded PST copies can live
              on a secondary drive or network share (NAS) while keeping the SQLite index local.
            </p>
          </form>
        ) : null}

        {storageError || location.storage_last_error ? (
          <p role="alert">{storageError ?? location.storage_last_error}</p>
        ) : null}
      </section>
    </>
  );
}
