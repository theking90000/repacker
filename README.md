# NetworkRepacker

**Share a huge folder with a single link.**

NetworkRepacker is a small Windows desktop app that makes it easy to distribute large compressed *repacks*, such as game installs, asset libraries or project folders. To some extent, it also helps you create them.

- Upload a folder once to your own S3-compatible storage.
- The app gives you one public HTTPS link.
- Anyone with the app can paste that link and get the exact same folder back.
- No account, no access keys and no extra software are needed on the receiving side.

## How it works

**Share:** add your S3 storage under **Connections**, pick a folder in **Export**, then copy the link when the upload is done.

**Receive:** paste the link in **Restore** and choose a new destination folder.

Both transfers can be interrupted and resumed later.

## Building from source

Requirements: stable Rust and the MSVC C++ build tools with the Windows SDK.

```powershell
cargo build --release
```
