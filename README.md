# pst2md

**A private, single-executable desktop reading room for very large Outlook archives.**

Double-click `pst2md.exe` and a native desktop window opens — no browser tab, address bar, or localhost bookmark. Point it at one or more `.pst` or `.ost` files (15 GB each by default). It reads the archives with a pure-Rust parser, converts messages and attachments to Markdown, indexes everything in bundled SQLite FTS5, and gives you a fast two-pane search and reader interface with a source-archive filter.

Everything runs locally. There is no Python, Node.js, libpff, `readpst`, installer, service, account, cloud call, telemetry, or external API at runtime. The frontend, the PST parser, the document converters, and SQLite/FTS5 are all inside the executable. The window is rendered by the WebView2 runtime that ships with Windows 10/11.

---

## Quick start

1. Put `pst2md.exe` in a writable folder.
2. Double-click it, or run:

   ```powershell
   .\pst2md.exe
   ```

3. The **pst2md** desktop window opens. On launch it checks the database, FTS5 index, PST engine, attachment store, connected archives, and desktop window, then shows a connection summary. Click **Enter reading room** to dismiss it; click the **Local only** pill at any time to reopen it.
4. Choose **Add archive**:
   - **Local path** reads the PST/OST where it already lives. The archive is not copied.
   - **Upload a copy** sends it in resumable chunks from the desktop window.
   - Add optional comma-separated **Tags** in either mode. Tags appear in the import details and can help you find the archive by name or tag in **Scope**.

Import as many PST/OST files as you need. Each completed import appears in the sidebar filter. The library stores one copy per `Message-ID` and links it to every archive that supplied it. Archive summaries and scoped search include those links. Results and the reader show the source and folder of the stored copy. Older libraries retain their original source links, and reimporting an older overlapping archive records its previously skipped messages under the new import.

Local state is created in `data\` beside the executable:

```text
pst2md.exe
data\
├── pst2md.db          SQLite library + FTS5 indexes
├── attachments\       original attachments + extracted Markdown, by email id
├── exports\           one YAML-frontmatter Markdown file per email
├── sources\           assembled uploads
├── uploads\           in-progress upload chunks
├── webview\           private WebView2 profile for the desktop window
├── tmp\
└── backups\
```

The local API still listens on `127.0.0.1:8765` for the embedded UI, but the default launch never opens a browser. Use `--headless` only for automation or API integration; it starts the same service without a window at the configured host and port.

Use `--data-dir` or `PST2MD_DATA_DIR` to keep the library somewhere else.

### Move the database or file storage

Click the **Local only** pill to manage storage locations:

- **Database location (local drive only):** Choose **Move…** (or click **Browse…** in the desktop window), pick a folder on a local drive, then close and reopen pst2md. A native progress window shows copy and integrity-check progress before the main window opens. If the move fails, the old database stays in use and the panel shows why. Network shares and mapped network drives are rejected for SQLite, even when set via `--db-path` / `PST2MD_DB_PATH`.
- **File storage (attachments, exports & uploads):** Choose **Move…** under **File storage** to place `attachments\`, `exports\`, and `sources\` in a separate folder — including a secondary disk or mapped network drive/NAS — while keeping `pst2md.db` fast and safe on a local drive. `--storage-dir` / `PST2MD_STORAGE_DIR` override the saved location and disable moving from the UI.

Saved locations are kept in `data\db-location.json`. If a moved database or storage folder is missing on launch (for example, the drive is unplugged), pst2md stops with an error and does not start an empty library.

---

## What it does

- **Opens a real desktop window.** A Tao/Wry shell hosts the embedded React UI in WebView2 with a private profile under `data\webview`. External links open in the system browser; the app window itself never navigates away. The executable has no console window in release builds.
- **Reads PST and OST directly.** A pure-Rust stack (`pst-markdown` + `outlook-pst-ost`) handles Unicode and ANSI Outlook stores and reads attachment subnodes, including long filenames.
- **Builds a durable local library.** SQLite in WAL mode stores messages, attachment metadata, extracted text, import state, and errors. FTS5 with `porter unicode61` provides ranked full-text search over email bodies and attachment text.
- **Supports many archives.** The import queue accepts multiple PST/OST sources, including local paths and uploads, one worker at a time. The library exposes per-archive counts, date ranges, source labels, an archive filter, and a source badge on each result.
- **Converts useful documents to Markdown.** PDF, DOCX, XLSX/XLSM/XLS, PPTX, CSV, HTML/HTM, TXT/MD, EML, and Outlook MSG attachments are converted. Original files are always retained.
- **Produces portable exports.** Each message gets a Markdown file with YAML frontmatter and relative links to its original attachments and extracted Markdown. The body and converted attachment text are also available in the UI and search index. Exports and attachment downloads use the normal Windows **Downloads** folder.
- **Cleans email HTML.** Scripts, styles, forms, embedded objects, and images (including tracking pixels and inline images) are skipped. Links are preserved as Markdown.
- **Handles duplicates correctly.** `Message-ID` is unique across every archive. Missing IDs receive a deterministic synthetic ID derived from the message content, so interrupted imports can be safely re-run.
- **Resumes imports.** Progress is checkpointed after every batch (and at most every few seconds). A crash, cancel, or closed window resumes from the last committed message. Retry after cancel continues from the checkpoint.
- **Resumable uploads.** Chunk sessions survive service restarts and client retries; assembled uploads get a SHA-256 digest.
- **Streams progress.** A single background worker publishes import snapshots and progress over SSE. Reads and searches remain responsive while an import is running.
- **Shows connection health on launch.** A startup panel reports the database, indexed rows, connected archives, PST/OST engine, attachment storage, and window mode, with a recheck button.
- **Serves the UI from the executable.** The production React bundle is embedded with `rust-embed`. `frontend/dist` is not needed at runtime.

---

## Search

The app searches for all entered terms by default. Quotes preserve a phrase, and punctuation in words such as `well-being` and `C++` is handled by the search tokenizer. Open **Syntax** and enable **Advanced search syntax** for FTS5 operators:

```text
energy
"smart energy"
energy OR hydrogen
meeting NOT cancelled
project*
```

Results are ranked across message bodies and attachment text. Snippets keep the highlighted terms the UI renders.

Search is **global by default**. A compact **Scope** selector sits directly under the search box, always visible even when the Filters panel is collapsed:

- **All archives** searches every imported PST/OST together
- choosing one archive searches only that upload and updates the search placeholder and result count
- the selected archive can be cleared with its **×** control; the **All archives** scope is the default

The metadata filters can be combined with either scope:

- sender — a searchable dropdown over every sender facet, matching display name or address
- folder (exact path)
- date range (`YYYY-MM-DD`, inclusive, with the start on or before the end)
- has attachments / has no attachments

Every result includes the message metadata, folder, source-archive label when more than one archive is connected, attachment count, and matching snippet. The reader shows the full Markdown body, the source archive, attachment cards, original-file downloads, and extracted Markdown previews.

Malformed advanced syntax returns HTTP `422` with syntax guidance. API callers can pass `literal=true` to use the app's default keyword search.

---

## Import behavior

Only one import worker runs at a time. This keeps disk I/O predictable and avoids competing SQLite writers.

For each item:

1. Read MAPI metadata and body through `pst-markdown`.
2. Read the raw HTML body and attachment subnodes through `outlook-pst-ost`.
3. Convert the body to Markdown.
4. Deduplicate by `Message-ID`.
5. Write original attachments, convert them, and write extracted Markdown beside them.
6. Insert message/attachment rows and FTS records.
7. Write the YAML Markdown export.
8. Commit the batch and update the resume checkpoint.

Import counters are persisted with the same transaction as the messages, so progress cannot claim work that was rolled back.

- Local path imports read the archive in place.
- Upload imports are assembled in `data\sources\`.
- The source archive is never modified or deleted.
- A cancelled import keeps its committed messages and checkpoint.
- A failed import can be retried; existing `Message-ID`s are skipped automatically.

---

## Attachment conversion

| Type | Result |
| --- | --- |
| PDF | Per-page text (encrypted/password-protected PDFs are reported and left as originals) |
| DOCX | Paragraphs, headings, and lists |
| XLSX / XLSM / XLS | Sheet tables |
| PPTX | Slide text |
| CSV | Tables |
| HTML / HTM | Clean Markdown with links |
| TXT / MD | Text/Markdown |
| EML | Message body and headers |
| MSG | Outlook message body, headers, and attachment names |
| Images / binaries / legacy `.doc` `.ppt` | Kept as original files; marked unsupported |

Extracted Markdown is stored in the database (`markdown_text`) and written beside the raw attachment. A conversion failure is recorded per attachment and shown in the reader; it never aborts the message or import.

Filesystem names are sanitized for Windows, while the original attachment filename is preserved in the UI and metadata.

---

## Configuration

Precedence: **command line > environment > `.env` > defaults**.

The executable looks for `.env` in the working directory and beside the executable.

| CLI flag | Environment | Default |
| --- | --- | --- |
| `--data-dir` | `PST2MD_DATA_DIR` | `data` beside the executable |
| `--db-path` | `PST2MD_DB_PATH` | `<data-dir>/pst2md.db` |
| `--storage-dir` | `PST2MD_STORAGE_DIR` | `<data-dir>` (optional separate folder for attachments/exports/sources) |
| `--host` | `PST2MD_HOST` | `127.0.0.1` |
| `--port` | `PST2MD_PORT` | `8765` |
| `--chunk-size` | `PST2MD_CHUNK_SIZE` | `52428800` (50 MiB) |
| `--max-pst-bytes` | `PST2MD_MAX_PST_BYTES` | `16106127360` (15 GiB) |
| `--max-attachment-bytes` | `PST2MD_MAX_ATTACHMENT_BYTES` | `262144000` (250 MiB) |
| `--max-body-bytes` | `PST2MD_MAX_BODY_BYTES` | `20971520` (20 MiB) |
| `--batch-size` | `PST2MD_BATCH_SIZE` | `500` |
| `--max-xlsx-rows` | `PST2MD_MAX_XLSX_ROWS` | `10000` |
| `--max-spreadsheet-cols` | `PST2MD_MAX_SPREADSHEET_COLS` | `64` |
| `--max-pdf-pages` | `PST2MD_MAX_PDF_PAGES` | `2000` |
| `--headless` | `PST2MD_HEADLESS` | `false` (open the desktop window) |
| `--allowed-source-dirs` | `PST2MD_ALLOWED_SOURCE_DIRS` | unrestricted |

`PST2MD_ALLOWED_SOURCE_DIRS` is a semicolon-separated list. When set, local path imports must resolve inside one of those directories.

Example `.env`:

```dotenv
PST2MD_PORT=8765
PST2MD_DATA_DIR=D:\pst2md-library
PST2MD_ALLOWED_SOURCE_DIRS=D:\Archives;E:\Exports
PST2MD_HEADLESS=false
```

The server binds to loopback by default. It has no authentication; do not expose it to an untrusted network. If you bind to a LAN address, put a trusted reverse proxy or firewall in front of it. `--headless` is intended for local automation and tests; it implies no desktop window but does not weaken the loopback default.

---

## Build from source

Requirements:

- Rust 1.88 or newer, `x86_64-pc-windows-msvc` toolchain
- Visual Studio Build Tools with the MSVC C++ workload (for bundled SQLite and the desktop shell)
- WebView2 Runtime (included with Windows 11 and current Windows 10; also installed by Microsoft Edge)
- Node.js 20+ and pnpm only if you change the UI

Build the UI once (already embedded in a release build):

```powershell
pnpm --dir frontend install
pnpm --dir frontend build
```

Build the executable:

```powershell
cargo build --release
Copy-Item target\release\pst2md.exe .\pst2md.exe
```

Or run the helper, which does both and copies the result to the project root:

```powershell
.\build.ps1
```

Stop the running app before replacing `pst2md.exe`; Windows locks the executable while it is running. Use `.\build.ps1 -SkipFrontend` when the UI bundle has not changed.

The target uses static MSVC runtime linking (`.cargo/config.toml`), so the executable does not need a separately installed Visual C++ redistributable.

For development:

```powershell
cargo run -- --data-dir .scratch\devdata --port 8787 --headless
```

`--headless` is the convenient development mode because it leaves the terminal free for logs. Omit it to open the native desktop window against the same data. The Vite dev server is not required; the embedded production bundle is used. Run `pnpm --dir frontend build` and rebuild Rust after UI changes.

The desktop shell uses `tao` and `wry`; WebView2 is a Windows system component, not a bundled browser. The release executable uses the static MSVC CRT and still has no Python, Node.js, or Visual C++ redistributable dependency.

### Tests

```powershell
cargo test
```

Set `PST2MD_TEST_PST` to a real `.pst` file to enable the optional end-to-end parser/import tests:

```powershell
$env:PST2MD_TEST_PST = "D:\Archives\sample.pst"
cargo test -- --nocapture
```

The suite covers PST traversal and attachment extraction, a complete import with duplicate handling, document conversion, HTML cleaning, and Markdown export.

---

## Source map

```text
src/
├── main.rs          native/headless startup, service runtime, error dialog
├── desktop.rs       Tao window + Wry WebView2 shell and window icon
├── startup.rs       connection-health report for the launch panel
├── relocate.rs      moving the database to another folder
├── api.rs           all HTTP routes, SSE, static UI, downloads
├── config.rs        CLI/environment settings
├── db.rs            SQLite connection, schema, import/upload rows
├── schema.sql       shared schema + FTS5 + Rust checkpoints
├── archive.rs       pst-markdown wrapper and mail normalization
├── pstraw.rs        raw HTML/attachment extraction via outlook-pst-ost
├── markdown.rs      HTML/document conversion and YAML exports
├── importer.rs      single background import pipeline + checkpoints
├── jobs.rs          one-at-a-time import queue and recovery
├── search.rs        FTS5 search, snippets, facets, reader queries
├── uploads.rs       resumable chunk uploads and assembly
├── events.rs        SSE broadcast broker
└── utils.rs         paths, filenames, dates, formatting

frontend/            React 19 + TypeScript + Tailwind source
frontend/dist/       production UI embedded into the executable
tests/               Rust integration tests
```

The executable does not read `frontend/dist/` or any Node modules at runtime.

---

## API surface

Same-origin JSON API used by the bundled UI:

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/health` | Liveness, database, engine, mode, capabilities |
| GET | `/api/startup` | Launch readiness checks and archive summary |
| GET | `/api/overview` | Facets, stats, archives, imports, limits |
| GET | `/api/archives` | Per-archive counts, status, date ranges |
| GET | `/api/imports` | Import history |
| POST | `/api/imports/local` | Queue a local `.pst`/`.ost` path with optional `tags` |
| GET | `/api/imports/{id}` | Import detail + recent errors |
| DELETE | `/api/imports/{id}` | Remove a finished/failed/cancelled archive and its exclusive emails |
| POST | `/api/imports/{id}/retry` | Retry failed/cancelled import |
| POST | `/api/imports/{id}/cancel` | Cancel active import |
| POST | `/api/uploads/init` | Start/resume a chunked upload with optional `tags` |
| GET | `/api/uploads/{id}` | Upload progress |
| PUT | `/api/uploads/{id}/chunks/{index}` | Upload one chunk |
| POST | `/api/uploads/{id}/complete` | Assemble and queue the archive |
| DELETE | `/api/uploads/{id}` | Abandon a pending upload |
| GET | `/api/search` | Search/browse with `sender`, `folder`, `archive_id`, date, attachment filters |
| GET | `/api/emails/{id}` | Full message and attachments |
| GET | `/api/emails/{id}/markdown` | Download the exported `.md` |
| GET | `/api/attachments/{id}/download` | Download the original file |
| GET | `/api/attachments/{id}/markdown` | Extracted attachment text |
| GET | `/api/events` | SSE snapshots and import progress |
| GET | `/api/database` | Database & file-storage locations and any pending moves |
| POST | `/api/database/move` | Move the database to `folder` on next launch |
| DELETE | `/api/database/move` | Cancel the pending database move |
| POST | `/api/storage/move` | Move attachments/exports/sources to `folder` on next launch |
| DELETE | `/api/storage/move` | Cancel the pending file-storage move |
| POST | `/api/dialogs/pick-archive` | Open native Windows `.pst`/`.ost` picker (desktop mode) |
| POST | `/api/dialogs/pick-folder` | Open native Windows folder picker (desktop mode) |

File downloads are restricted to canonical paths inside the configured `attachments/` and `exports/` roots. In the desktop window they are handed to WebView2's normal download flow, so they land in the user's Downloads folder; in headless mode the browser handles them normally.

---

## Data safety

- The source archive is opened read-only and never modified.
- Raw attachments and the original archive are retained even if conversion fails.
- Message batches and their counters commit atomically.
- Import checkpoints let a restarted process continue after the last committed message.
- Search and reading work offline; the server does not fetch URLs from email content.
- UI remote images are blocked by CSP; email image tags are stripped during conversion.
- Safe filename sanitization and path containment protect attachment/download paths.
- Stop the app before copying the `data/` directory. For a database-only backup, use SQLite's backup API or copy the whole folder while stopped.

A pre-migration database backup created during the Rust conversion lives under `data/backups/` on this machine. Keep it until you are satisfied with the library.

---

## Known limitations

- Scanned PDFs are not OCR'd; image-only PDFs yield a "no extractable text" note.
- Legacy binary `.doc`/`.ppt` files are retained but not text-extracted. `.xls` is supported through the spreadsheet reader.
- Encrypted/password-protected documents are not decrypted; the original is preserved and the error is recorded.
- Bcc recipients and some Exchange-specific sender addresses may be unavailable in the source MAPI properties; the UI emphasizes To/Cc and the available sender metadata.
- Conversion runs inside the import worker. A very large or pathological document can delay progress until the per-file safety limits stop it.
- The desktop window requires the Windows WebView2 Runtime. Windows 11 and current Windows 10 include it; if it is missing, pst2md reports that in a native error dialog. The executable still runs with `--headless` without a window.
- Closing the desktop window stops the local service. An import checkpoints continuously and resumes on the next launch; give it a moment to finish the current batch before closing.
- There is no authentication; the default loopback binding is the security boundary.
