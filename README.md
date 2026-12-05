# <img src="assets/icon-256.png" alt="" width="40" align="absmiddle"> RepackStream

**A fast repack tool to distribute huge folders with a single link.**

RepackStream is a small Windows desktop app for anyone who needs to hand out large *repacks*, such as game installs, asset libraries or project folders, without zipping them, babysitting uploads or explaining a download procedure.

- You send a folder of hundreds of gigabytes once, to your own S3-compatible storage. If the connection drops, it picks up where it left off.
- You get one link to share, or one small `.exe` that does everything.
- People get the exact same folder back at full speed, with no account, keys or installation.

## How it works

**Share:** add your S3 storage under **Connections**, pick a folder in **Export**, then copy the link when the upload is done.

<p>
  <img src="docs/screenshots/export.png" alt="Export page with an S3 connection and a source folder" width="640">
</p>
<p>
  <img src="docs/screenshots/upload-progress.png" alt="Upload in progress with throughput and compression savings" width="640">
</p>
<p>
  <img src="docs/screenshots/export-done.png" alt="Finished export with the public restore link" width="640">
</p>

**Receive:** paste the link in **Restore** and choose a new destination folder.

Both transfers can be interrupted and resumed later.

## Extractor

Under **Create an extractor**, paste an export link to get a single standalone `.exe`. When it is opened, it asks where to extract, then downloads and rebuilds the folder. Nothing to install, and no configuration or keys are included.

<p>
  <img src="docs/screenshots/extractor-dialog.png" alt="Extractor asking where to extract" width="476">
</p>
<p>
  <img src="docs/screenshots/extractor-progress.png" alt="Extraction in progress" width="560">
</p>

## Building from source

Requirements: stable Rust and the MSVC C++ build tools with the Windows SDK.

```powershell
cargo build --release
```

## License

MIT, see [LICENSE](LICENSE).
