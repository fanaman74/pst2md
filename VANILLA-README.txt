pst2md 0.2.0 — vanilla portable app
==================================

This zip contains only what is needed to run pst2md on another Windows laptop.
No library, PST, attachments, database, source code, or Python/Node runtime is
included. The app creates a fresh data\ folder beside itself on first launch.

Run it
------
1. Extract the whole `pst2md` folder to a writable location, for example
   C:\pst2md or D:\Apps\pst2md. Do not run it from inside the zip.
2. Windows 10/11 requires the Microsoft Edge WebView2 Runtime. Windows 11 and
   current Windows 10 include it; it is also installed with Microsoft Edge.
3. Double-click pst2md.exe (or run .\start.ps1).
4. The native desktop window opens. No browser, no installer, no admin rights.
5. The first launch creates:
     data\pst2md.db
     data\attachments\
     data\exports\
     data\sources\
     data\webview\
6. In the app choose Add archive, then import a PST/OST from this laptop.

The launch panel checks the fresh database, FTS5 index, PST/OST engine,
attachment store, archive list, and desktop window.

Included files
--------------
pst2md.exe        the application
start.ps1         convenience launcher
README.md         full feature/configuration documentation
.env.example      optional configuration template
VANILLA-README.txt this file
SHA256SUMS.txt    expected SHA-256 for pst2md.exe

Verify the executable
---------------------
From the extracted folder, run this in PowerShell:

  $expected = (Get-Content .\SHA256SUMS.txt -Raw).Trim().Split(' ')[0]
  (Get-FileHash .\pst2md.exe -Algorithm SHA256).Hash -eq $expected

True means the executable matches the supplied checksum. A checksum distributed
with the ZIP helps detect corruption. Publisher verification requires a trusted
source for the checksum or a publisher signature.

Notes
-----
- Static MSVC runtime: no Visual C++ redistributable is needed.
- No Python, Node.js, libpff, readpst, or external service is used.
- The local API binds to 127.0.0.1 only and has no authentication. Do not expose
  it to an untrusted network.
- For headless/API use: pst2md.exe --headless --port 8765
- If you later move an existing pst2md library, copy its data\ folder beside
  pst2md.exe on the destination and launch normally. The app automatically
  remaps stored attachment/export paths to the new folder on first launch.
- Downloads use the normal Windows Downloads folder.
