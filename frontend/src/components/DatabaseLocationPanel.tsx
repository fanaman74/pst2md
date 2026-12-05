import { useEffect, useState, type FormEvent } from "react";
import { cancelDatabaseMove, fetchDatabaseLocation, requestDatabaseMove } from "../lib/api";
import type { DatabaseLocation } from "../types";

export function DatabaseLocationPanel() {
  const [location, setLocation] = useState<DatabaseLocation | null>(null);
  const [editing, setEditing] = useState(false);
  const [folder, setFolder] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    fetchDatabaseLocation(controller.signal)
      .then(setLocation)
      .catch((reason: unknown) => {
        if (!controller.signal.aborted) {
          setError(reason instanceof Error ? reason.message : "Could not read the database location.");
        }
      });
    return () => controller.abort();
  }, []);

  async function run(action: () => Promise<DatabaseLocation>) {
    setBusy(true);
    setError(null);
    try {
      setLocation(await action());
      setEditing(false);
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : "The request failed.");
    } finally {
      setBusy(false);
    }
  }

  function submit(event: FormEvent) {
    event.preventDefault();
    void run(() => requestDatabaseMove(folder));
  }

  if (!location) return error ? <div className="db-location"><p role="alert">{error}</p></div> : null;

  return (
    <section className="db-location" aria-label="Database location">
      <div className="db-location-row">
        <div className="db-location-copy">
          <strong>Database location</strong>
          {location.path}
        </div>
        {!location.pinned && !location.pending_path && !editing ? (
          <button type="button" className="startup-recheck" onClick={() => setEditing(true)}>
            Move…
          </button>
        ) : null}
      </div>

      {location.pinned ? <p>Set by --db-path or PST2MD_DB_PATH; change it there.</p> : null}

      {location.pending_path ? (
        <div className="db-location-row">
          <p className="db-location-copy" role="status">
            Close and reopen pst2md to move it to {location.pending_path}. The window can take a
            while to appear while a large database is copied.
          </p>
          <button
            type="button"
            className="startup-recheck"
            disabled={busy}
            onClick={() => void run(cancelDatabaseMove)}
          >
            Cancel move
          </button>
        </div>
      ) : editing ? (
        <form onSubmit={submit}>
          <div className="db-location-row">
            <input
              autoFocus
              aria-label="New database folder"
              placeholder="Folder on a local drive, e.g. D:\pst2md"
              value={folder}
              onChange={(event) => setFolder(event.target.value)}
              spellCheck={false}
            />
            <button type="submit" className="startup-recheck" disabled={busy || !folder.trim()}>
              Move on restart
            </button>
            <button
              type="button"
              className="startup-recheck"
              onClick={() => {
                setEditing(false);
                setError(null);
              }}
            >
              Cancel
            </button>
          </div>
          <p>
            Only the database file moves; attachments and exports stay in the data folder. The old
            file is deleted once the copy passes an integrity check.
          </p>
        </form>
      ) : null}

      {error || location.last_error ? <p role="alert">{error ?? location.last_error}</p> : null}
    </section>
  );
}
