# Rusty Quicklook

<img src="assets/rusty-quicklook.png" alt="Rusty Quicklook logo" width="128" height="128">

Rusty Quicklook is a native Windows file preview app written in Rust. Select a file in Explorer and press Space to preview it. The current alpha targets Windows 11 x64. The [platform matrix](docs/platforms.md) distinguishes the tested desktop from proposed release targets, including Windows 10 and ARM64 compatibility probes.

The project aims to open previews faster and use less memory than QuickLook. The [roadmap](progress.md) tracks the native viewer runtime, upcoming renderers and matched performance comparisons.

## Build and run

When upgrading from QuickLook-WRust, quit the previous tray app before launching Rusty Quicklook. Existing settings remain in the same folder. If startup was enabled, toggle it off and back on in the new app to register the renamed executable.

Use the Microsoft C++ build tools with a Windows SDK and Rust 1.89 or later. CI pins Rust 1.100.1.

```powershell
cargo build --release --locked --bins
# Optional x64 PDFium profile, including encrypted PDFs (Python 3.10+)
python scripts/stage-pdfium.py --directory target/release
python scripts/platform-probe.py --require-pdfium
./target/release/rusty-quicklook.exe
./target/release/rusty-quicklook.exe --invoke 'C:/example/notes.txt'
```

For a build without PDFium, omit both Python commands. The staging script downloads the pinned runtime and license notices. Without a verified DLL, basic PDF previews use Windows.Data.Pdf. The [platform probe](scripts/platform-probe.py) can also inspect a build without requiring PDFium when run without arguments.

In Explorer, select a file and press Space. Use the tray menu to choose a file, open settings, reload settings, restart or quit. The preview exposes native window controls, pin, default open and a More menu. F5 reloads, F11 toggles fullscreen, and Escape closes the active preview. Holding Space for 750 ms can close its transient preview on release.

A second invocation sends its command to the current per-user Windows session. The public controls are `--toggle`, `--invoke`, `--switch`, `--close`, `--reload`, `--fullscreen`, `--open`, `--forget`, `--settings`, `--reload-settings` and `--quit`. Pass a path as the first argument with optional `--top` or `--pin` to request a combined preview action.

## Viewers and native plugins

The English preview starts with **Always on top** enabled unless your settings specify `"topmost": false`. **Pin** keeps the current file in its own window. **More** offers other enabled viewers for the current file. Choosing **Reopen as File information** or **Reopen as Text** affects only that preview. F5 restores automatic viewer selection.

External viewers are off by default. The [native plugin contract](docs/plugin-protocol.md) describes the registry, digest approvals, settings overrides and isolated worker process. The [example worker](examples/preview_worker.rs) returns a document and a line navigation action. The standard Markdown path uses Rich Edit. HTML, full document views and media playback use the WebView2 Runtime on demand. Playable streams depend on available codecs.

Keep `rusty-quicklook-thumbnail.exe` beside `rusty-quicklook.exe` for image previews and embedded design thumbnails. This bundled worker decodes known PNG previews in CDR, FIG, KRA, PDN, PIP, PIX, Sketch, XD and XMind containers up to 32 MiB. It returns at most 512 × 512 pixels. Files without a usable preview fall back to the Windows thumbnail cache or a shell icon. Thumbnail actions in **More** include zoom, fit, inversion, copy and PNG export.

Folder summaries count local entries and label partial totals. The scanner skips reparse points and online-only entries. **Download and preview** in **More** allows the cloud provider to fetch an online-only file for that request.

## Archive previews

The read-only archive browser shows the name, type and uncompressed size of each entry. Double-click a folder or press Enter in the list. Backspace and the parent row return to the previous level. **More** includes folder navigation and a shortcut to the archive root. The host never extracts members to disk or opens a path from an archive.

Keep `rusty-quicklook-thumbnail.exe` beside the app for archive previews too. The [registered formats](src/archive.rs) include ZIP packages, TAR, compressed streams, 7z, RAR, CFB, ASAR and Chromium PAK v5. The viewer can inspect one level of small stored or deflated ZIP members. Encrypted or split archives can show a partial listing or an information message. The reader does not ask for passwords or open adjacent volumes.

Input is capped at 32 MiB. Listings are limited to 20,000 entries, 24 path components and a 2 MiB reply. The caption flags skipped or truncated entries. A listing is a metadata preview and does not verify the integrity of every member.

## Image previews

The image canvas fits the preview to the window. Scroll to zoom and drag the enlarged image to pan. **More** offers fit, zoom, white background, copy and PNG export. Static images support inversion. Animations offer pause and play, and start paused when Windows client area animation is disabled. Copy and export use the current decoded frame at preview resolution.

The [extension list](src/thumbnail.rs) includes JPEG, PNG, GIF, WebP, BMP, ICO, TIFF, APNG and additional raster formats. SVG rendering supports vector geometry with external resources, embedded image references and text disabled. Camera formats use an embedded JPEG when available. The caption shows dimensions, orientation and applicable frame or scaling details. Files above 32 MiB or outside the decoder budgets return to file information. Large animations may show just their first frame.

## Text previews

The reader opens up to 5 MiB of input. Use **More** for page navigation, wrapping, line numbers, reading direction, zoom and selection. With the reader focused, Ctrl+Page Down and Ctrl+Page Up move between pages. Ctrl with plus or minus changes zoom. Ctrl with left or right Shift selects reading direction. Basic code highlighting is available for recognized text up to 512 KiB. The reader treats RTF markup as literal text.

The optional `text` object in settings accepts `wrap`, `line_numbers`, `highlight` and `font_size`. Defaults are true, true, true and 14. Compatible JSON spellings include `WordWrap`, `ShowLineNumbers`, `UseFormatDetector` and `FontSize`.

## Settings and verification

The tray can create and open `%APPDATA%\QuickLook-WRust\settings.json`. Place a `portable.lock` marker next to the binary to use its `UserData` directory. The schema is version 1. Boolean keys include `show_tray`, `topmost`, `focus_on_open`, `close_on_lost_focus`, `close_on_space_hold`, `show_in_taskbar`, `show_transition`, `show_reload`, `auto_reload` and `allowlist_enabled`. Set `theme` to `system`, `light` or `dark`. Extension lists use `extension_allowlist` and `extension_blocklist`. Reload settings from the tray or CLI after editing.

Run the Rust checks and use PowerShell 7 for the native smoke script.

```powershell
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo build --release --locked --bins --example preview_worker
pwsh -File ./scripts/native-smoke.ps1 -Binary ./target/release/rusty-quicklook.exe -Worker ./target/release/examples/preview_worker.exe
```

The native smoke script uses a unique data directory and generated files. It checks resident commands, Unicode input paths, generation changes, fullscreen round trips, closure and shutdown without restarting an installed QuickLook. It collects application-level timing and private memory samples. Enable opt-in JSONL timing for local diagnostics by setting `QUICKLOOK_WRUST_TRACE=1` before starting the resident process. The [reference replay guide](scripts/reference-smoke.md) explains how to collect comparable upstream data in a separate test session.

## Explorer preview results

On one Windows 11 x64 desktop, two sequential QuickLook 4.6.0 portable runs and one Rusty Quicklook release run matched **19 checks across 12 scenarios**. The [cases](scripts/reference-smoke-cases.json) cover selection, keyboard behavior, Unicode paths and visible preview content. Separate runs confirmed Escape, holding Space and opening a nested ZIP folder. Both QuickLook runs needed a second Space on the Unicode file after arrow navigation. The CSV content check passed even though Rusty Quicklook left keyboard focus in Explorer. See [open issues](progress.md#preview-issues).

### Sampled private memory (MiB)

Each cell sums private bytes for the resident process and its descendants. The same ten local fixtures were used with one app running at a time. Rust tracing was enabled. Idle was sampled after ten seconds and recovery four seconds after the final close.

| Sample | QuickLook A | QuickLook B | Rusty Quicklook |
|---|---:|---:|---:|
| Idle | 208.68 | 210.88 | 2.48 |
| Text | 304.62 | 303.95 | 3.66 |
| Rust source | 293.62 | 293.12 | 3.64 |
| Bitmap | 295.92 | 293.47 | 4.38 |
| PDF | 305.27 | 305.23 | 11.59 |
| CSV | 370.83 | 370.43 | 4.44 |
| ZIP | 371.78 | 368.86 | 3.98 |
| Folder | 372.93 | 368.59 | 5.28 |
| Unknown extension | 314.01 | 306.91 | 6.91 |
| After close | 238.16 | 237.50 | 6.93 |

These are snapshots of committed private memory on a shared desktop. Peak memory, private working set and opening latency were not measured here. Default scaling, viewer features and rendering quality differed. A [paired benchmark](progress.md#paired-performance-benchmark) with equivalent output is still pending.

## Current scope

The core path uses Win32, native controls, Shell COM and Rust preview workers. Explorer and Desktop selection and Everything 1.5 have code paths. The [implementation status](progress.md#p0-p2-implementation-status) identifies which flows have been exercised and lists pending shell and rendering coverage.

Existing QuickLook plugin and WPF compatibility are reserved for a later, separately confirmed release. See the [current scope decision](agents.md#current-release-scope).

## Upstream reference

QL-Win QuickLook is the behavior and benchmark reference. The [upstream analysis](agents.md#reference-and-evidence) records the pinned source revision, the QuickLook 4.6.0 portable release and the evidence used in the roadmap.

## License

Rusty Quicklook is licensed under the [Apache License, Version 2.0](LICENSE). Upstream QuickLook and third-party dependencies are governed by their respective licenses. Use `cargo metadata --locked --format-version 1` to inspect the declared licenses of Cargo dependencies.
