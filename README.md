# NetworkRepacker

**Share a huge folder with a single link.**

NetworkRepacker is a small Windows desktop app that makes it easy to distribute large compressed *repacks* (game installs, asset libraries, project folders and the like) and, to some extent, to create them. You upload a folder once to your own S3-compatible storage. The app gives you one public HTTPS link. Anyone with the app can paste that link and get the exact same folder back, with no account, no access keys and no extra software.

It is built for real-world sizes: archives of a few hundred gigabytes that mix thousands of tiny files with files of tens of gigabytes.

## Why

Sharing a big folder usually means making a giant archive first, filling your disk twice, then uploading a single fragile file that has to start over when the connection drops. NetworkRepacker skips all of that:

- **No intermediate archive.** The folder is read, compressed and uploaded on the fly, piece by piece.
- **Built-in compression.** Each piece is compressed and stored as is when compression would not help. The app shows how much space and bandwidth you saved.
- **Resumable both ways.** An interrupted upload continues where it stopped, without re-reading or re-uploading what is already done. A download can be paused, resumed later or cancelled.
- **Verified end to end.** Every piece is checked when it is downloaded, so the recipient gets exactly what you uploaded or a clear error.
- **Your storage, your rules.** Works with any S3-compatible provider. There is no third-party cloud, no server to run and no installer: it is a single executable.

## How it works

### Share a folder (Export)

1. Open **Connections** and add your S3 storage: endpoint, bucket, region and access keys. You can also give an optional public URL, for example a CDN in front of the bucket. You can keep several named connections.
2. Go to **Export**, pick the connection and the folder to share, and optionally a prefix (a "subfolder" in the bucket).
3. Click **Export / resume**. The **Transfers** dashboard shows the progress, throughput, compression savings and an estimate of the remaining time.
4. When it finishes, the app checks that the link is publicly reachable. Copy the link and send it to whoever needs the folder.

If the upload is interrupted, just click **Export / resume** again with the same folder. Already uploaded pieces are skipped. If the source folder has changed in the meantime (files added, removed, or with a different size or modification date), the export stops with a clear message instead of publishing something inconsistent.

### Get a folder (Restore)

1. Go to **Restore** and paste the link you received.
2. Choose where to put the folder. It must be a new folder: an existing one is never overwritten.
3. Click **Restore / resume**. You can pause, resume, or cancel and clean up at any time.

The recipient needs nothing but the app and the link.

## Good to know

- **Public access is up to you.** The bucket, or the CDN in front of it, must already allow anonymous reads. NetworkRepacker never changes your bucket permissions.
- **One export per prefix.** The link points to `<prefix>/manifest.json`. The app refuses to overwrite an existing export, so use a new prefix for each repack. Do not run two exports to the same prefix from different machines at the same time.
- **Where things are stored.**
  - Connections and settings are saved, only when you click **Save**, in `NetworkRepacker.s3.json` next to the executable. Secret keys in that file are encrypted for your Windows user account.
  - Upload progress is kept in a visible `NetworkRepacker-resume` folder inside the source folder. It is never uploaded.
- **What is copied.** File and folder contents and structure, including empty files and folders. Owners, permissions and ACLs are not.
- **Look and feel.** A Windows 11 style interface with light and dark themes that follow Windows, or can be switched from the sidebar.

## Status

Early development, before the first official release. Export, restore, resumable transfers on both sides and connection management all work. Large-scale testing is ongoing. The archive format may still change before v1.0, with no compatibility promise for exports made by development builds. The interface is currently in French. This README uses English names for its buttons and pages.

## Building from source

Requirements: stable Rust with Cargo, the Windows MSVC target and the MSVC C++ build tools with the Windows SDK.

```powershell
cargo build --release
```

The app is `target\release\NetworkRepacker.exe`: a single executable that opens a window. `cargo test --lib` runs the local test suite. The test against a real S3 bucket is ignored by default and needs explicit test credentials.

Technical design notes, in French and partly outdated, are in [SPECIFICATION.md](SPECIFICATION.md).
