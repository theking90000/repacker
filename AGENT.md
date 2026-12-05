# RepackStream — notes for coding agents

## Getting started

Windows-only **GUI application**, Rust (edition 2024) + egui, with a Fluent style close to Windows 11 (`src/theme.rs`: light/dark palettes, Segoe UI and Segoe Fluent Icons loaded from `C:\Windows\Fonts`, nothing embedded; `src/widgets.rs`: components). UI texts are written in place in French and English with `tr!`/`trf!` (`src/i18n.rs`). Start with `git status --short` and `git log -5 --oneline`, then read only the functions relevant to the next batch. This document is a handover point, not a licence to tackle every open topic. README.md describes the current GUI.

## Product and constraints

- Export a folder to S3-compatible storage, then restore that folder from a single public HTTPS URL, with no keys on the receiving side. Target archives around 200 GB, mixing thousands of tiny files and files of tens of GB. No full intermediate archive, third-party cloud, daemon or installer required.
- The source is a stable logical stream of ordered files. Independent 64 MiB blocks by default, possibly spanning files; zstd level 3, or raw when compression does not reduce the size. One S3 object per block, full GET/PUT, no need for Range/206. Public JSON manifest v1: relative paths, 64-bit offsets/lengths, codec and SHA-256 of the stored bytes.
- Publish at **`<prefix>/manifest.json`**, with no UUID subfolder. The internal session ID may stay. Publish the manifest after the blocks; never overwrite an existing export or an inconsistent session. The test server refused conditional PUT (501): do not promise mutual exclusion between several machines on the same prefix. Do not change S3 ACLs/policies to make a link public.
- Prefer a Unix-pipe style pipeline: bounded concurrency, backpressure, sliding window without waiting for a whole batch. Distinguish the resume unit from the processing unit. User reference: ~300 Mbit/s sustained upload in their trial, considered satisfactory; 1 Gbit/s is no longer a delivery threshold. The ~200 MB/s seen on download are useful bytes after decompression, not network throughput.
- No compatibility work for older archive formats before the first real release: a single current v1. Avoid invisible local side effects. Do not migrate/erase old state by surprise. Do not copy owners/groups/ACLs; keep only the light source metadata needed for resuming.

## Verified state

- S3 connection manager **in a dedicated window**: named connections (endpoint, bucket, region, optional public URL, keys and optional token), selection list on the upload screen. An old single-connection JSON is read as "Default".
- The JSON `RepackStream.s3.json` is saved explicitly **next to the EXE** (not the CWD), secret/token protected with Windows user DPAPI. GUI independent of `.aws`, no AppData fallback. Entering settings without saving is possible. The config path is protected against accidental export. Never read or log real secrets, never commit the JSON.
- Visible upload state at `<source>\RepackStream-resume` (`export.json` plan, marker, lock). Check that the folder belongs to the app before excluding it, without excluding nested namesakes; same exclusion during the final scan. No AppData fallback. After publication the plan is deleted, the marker/lock stay. **Upload resume is not yet block-fast.**
- Download: SHA-256 during the GET, decoding and writing in slices into staging, up to four GETs in flight. Durable writes before journaling; never overwrite the destination folder. Cooperative pause keeps resumability. Confirmed destructive cancel and post-success cleanup only touch the identified session; a small external lock remains. Download keeps its local resume check.
- Removing the redundant initial sync of non-empty files on a fresh download, while keeping the sync before a block is confirmed: local measurement (in-memory blocks, 2,500 files × 4 KiB, 3 runs/version) median 8.85 → 1.85 s before the first block; total 16.86 → 9.87 s. Not a network measurement.
- UI: manifest/preparation/resume check/transfer phases; average useful throughput in MB/s excluding preparation and pause, normal waits included. Upload total and ratio compare the bodies of confirmed new-block PUTs with their original size; no TCP counter and no double counting after resume.
- Extractor (`src/extractor.rs`): the "Create an extractor" tab copies the running EXE unchanged and appends `config JSON · u32 LE length · fixed marker` holding only the manifest URL. At startup only the trailer of `current_exe()` is read: no marker opens the normal app, invalid data shows an error, a valid link opens a small "Where to extract?" dialog that reuses the normal HTTPS restore. No registry, shortcuts, elevation or signing.

## Proposed next topic: upload resume without reprocessing confirmed blocks

**Expected:** if 199 GB out of 200 GB are confirmed and the source has not changed detectably, resume the rest without re-reading/recompressing those 199 GB and without verification GETs of confirmed objects. The current code may still walk the whole source twice, re-downloading existing blocks to recompute their hash.

1. Keep a small journal of block descriptors (index, offset, original/stored size, codec, SHA-256) in the visible state folder, durably marked after the PUT is confirmed. Reuse the descriptors in the final manifest. Skip confirmed ranges by offset, including when a block spans several files.
2. Compare source paths, sizes and dates with the plan. If a change is detectable, stop clearly. A modification that kept size and date may go undetected: no full source hash to work around this.
3. Only check remotely the PUTs left ambiguous by an interruption. A HEAD can reconcile an already known descriptor with the session identity and metadata; a metadata hash is not proof of content. Without proof, a clear error rather than an overwrite. Keep the normal SHA-256 on download and the prefix protections. Old resumes without a journal are not magically fast.
4. If a targeted test helps: local synthetic fixture, simulate a cut between a PUT and its journal entry, and check that confirmed ranges are neither re-read nor downloaded. Do not run transfers on a real bucket without agreement.

## Code map and working method

- `src/main.rs`: GUI (sidebar, Export/Restore/Transfers/Connections/Create an extractor pages, modal windows, notifications) and events; `src/theme.rs`, `src/widgets.rs`: design; `src/i18n.rs`: French/English; `src/s3_config.rs`: connections, JSON, DPAPI; `src/extractor.rs`: extractor trailer.
- `src/transport.rs`: S3 SigV4, collision/prefix, export and HTTPS download; `src/lib.rs`: inventory, encoding, core; `src/format.rs`: manifest and validation; `src/resume.rs`: resume/staging/locks; `src/windows.rs`: file system safeguards.
- Small batches and focused local commits, **no push** unless asked. Check `git diff --check` and the status; never include the user's own changes. Keep the code publishable on GitHub; no CI required for now.
- Tight quota and disk budget. No re-audit at the start of each batch, no large benchmark or autonomous suite by default. Group commands and use **the same Cargo directory**. PowerShell, from the repository: `cargo build --release`. Binary: `target\release\RepackStream.exe`. If it is open, do not kill the process or start a second build tree; ask for it to be closed. The owner does the manual testing.
