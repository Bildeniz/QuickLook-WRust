# Windows platform matrix

The alpha targets native Windows 11 x64. The proposed first release floor is Windows 11 24H2 (build 26100), subject to a clean install and replay on that build. The only observed desktop is build 26300. A later build passing does not establish a lower bound. Build numbers follow Microsoft's [Windows 11](https://learn.microsoft.com/en-us/windows/release-health/windows11-release-information) and [Windows 10](https://learn.microsoft.com/en-us/windows/release-health/release-information) release tables.

## Evidence and targets

**Observed** covers the listed test only. **Conditional** requires a named dependency or validation. **Unknown** has no working combination verified. No channel has passed the full P8-01 release matrix. For every row, keep the host, the selection provider process and the decoder architecture separate. The default provider below is Explorer.

| OS and base build | Rust host / shell | Channel | State and evidence | Next acceptance gate |
|---|---|---|---|---|
| Windows 11 26300 | x64 / x64 | Uninstalled release from Cargo | Observed on a non-elevated desktop. QuickLook 4.6.0 portable and Rust release matched [19 behavior checks](parity.md#observed-behavior). | P0-01b clean desktop replay, P0-07 matched measurements |
| Windows 11 26100 | x64 / x64 | Portable | Conditional proposed floor. No run on this build. | P8-01 isolated Explorer replay with writable and read-only locations |
| Windows 11 26200 | x64 / x64 | Portable | Conditional second target. No run on this build. | P8-01 repeat the same suite and display transitions |
| Windows 11 26100 / 26200 | x64 / x64 | Desktop installer | Unknown. Rust signed package pending. | P7-01 fresh install, upgrade, startup and removal |
| Windows 11 26100 / 26200 | x64 / x86 | Desktop file dialogs | Unknown. Dialog detection exists, selection unavailable. | P1-05 verify explicit decline or correct dialog item |
| Windows 10 19045 | x64 / x64 | Portable and installer | Unknown compatibility candidate. No support commitment. | P0-04 API and dependency checks, then separate P8-01 runs per channel |
| Windows 11 26100 / 26200 | ARM64 / ARM64 | Portable and installer | Unknown. SDK architecture exists, native binary, helpers and verified ARM64 PDFium package pending. | P7-01 and P8-01 native hardware replay per channel |
| Windows 11 26100 / 26200 | ARM64 / x64 | Emulated provider | Unknown. No cross-architecture selector evidence. | P1-05 test a named provider with matching privileges |
| Windows 11 26100 / 26200 | x64 or ARM64 / matching shell | Store | Unknown. Only upstream package identity was inspected. | P7-02 certify each package, activation and startup separately |
| Any | x86 host / any | All | Outside the initial native host scope. | Revisit only with a separate product decision |

The source pin includes x64 and ARM64 selection libraries. The 4.6.0 portable reference includes x86 and x64 selection libraries. These are reference payloads. Neither inventory establishes Rust compatibility. Keep the [original fixture manifest](../scripts/reference-smoke-cases.json) unchanged to preserve earlier recording identities.

## Shell, display and privilege boundaries

| Path | Current evidence | Remaining boundary |
|---|---|---|
| Local Explorer | Standard desktop selection, rename, arrow, hold and Escape observed | Tab changes, multiple windows and focus races pending |
| Desktop and Everything 1.5 | [Selection code](../src/windows/selection.rs) and unit coverage | Installed provider and actual focus required |
| Open and Save dialogs | Detected only | Decline without injecting keystrokes |
| Other file managers | [Provider backlog](parity.md#host-and-shell-backlog) | No support claim |
| Elevation | Embedded manifest requests asInvoker with uiAccess false. Probe ran without admin token. | Same session and integrity level are the baseline. Elevated targets, secure desktops and cross-session input are outside the verified path. |
| DPI | Embedded PerMonitorV2 and long-path opt-in. [Preview](../src/windows/preview.rs) handles DPI changes. | Two 1920 × 1080 monitors were present. Mixed scaling, transitions at 100%, 150% and 200%, restore and Snap remain pending. |
| Data | [Settings](../src/settings.rs) prefers an explicit data override, then portable.lock with sibling UserData, then the per-user roaming directory. | A test data override isolates settings only. It does not isolate keyboard hooks, desktop or OS caches. |

## Dependencies and failure cases

| Feature | Required component | Without it |
|---|---|---|
| Tray, file information and table | Interactive Windows desktop, Shell COM and native controls | No headless or service mode claimed |
| Text and fast Markdown | Windows Rich Edit | Reader availability and fallback must be checked on stripped images |
| Design previews and archive decoding | Matching rusty-quicklook-thumbnail.exe alongside the host | Treat missing worker as an incomplete deployment |
| Native PDF and password entry | Verified x64 PDFium DLL and bundled notices under runtimes/pdfium | Missing or rejected library selects Windows.Data.Pdf. Native password support requires PDFium. |
| HTML, full document views and media playback | [WebView2 Runtime](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution) plus compatible media codecs | Registration alone does not prove initialization, decoding or seeking. Test absent runtime and unsupported streams separately. |
| External Rust viewers | Approved manifest, matching entry point and working [worker isolation](../src/windows/sandbox.rs) | No in-process fallback for untrusted viewers |
| Build | MSVC tools, Windows SDK, Rust and locked Cargo dependencies | Python 3.10+ is used for staging and diagnostics only |

No minimum RAM, GPU or storage requirement has been measured. Private byte samples are not machine sizing recommendations. WPF and managed plugin hosting remain outside the release scope.

## Toolchain evidence

For the locked x64 MSVC graph, Cargo check of all targets failed on Rust 1.88.0 at lofty 0.24.0 because [Seek for Take](https://doc.rust-lang.org/std/io/struct.Take.html#impl-Seek-for-Take%3CT%3E) was introduced in Rust 1.89.0. The same check passed on 1.89.0 and 1.90.0. The release build and native smoke used 1.100.1. The declared floor applies to the current lockfile. Type checking alone does not prove runtime compatibility.

## Reproducible baseline

Use a clean standard-user interactive session with a single resident app, identical local fixture bytes, local non-synced storage, matching theme, monitor, DPI, power profile and provider. Disable provider sync for the baseline image, disconnect networking after provisioning dependencies and exclude online files and network shares from core timings. Record exact OS servicing revision, shell version, architecture, runtime versions, channel, settings, display scale and network state with each local run. The earlier desktop replay did not establish an offline or isolated environment.

Keep offline placeholders, explicit hydration, unavailable network shares, removable storage and online resources in separate cases. The [availability check](../src/windows/work.rs) recognizes offline and recall attributes. Confirm metadata-only handling before consent, bounded cancellation, and no stale result after selection changes. Never infer cloud-provider behavior from fixture files on a local disk.

## Local inspection

From the repository root after the [release build](../README.md#build-and-run), run `python scripts/platform-probe.py`. Add `--require-pdfium` for the PDF-enabled profile or `--directory PATH` for a staged layout. The probe reads PE headers, the embedded application manifest, runtime registration and the PDFium fingerprint. It does not execute the inspected application. Explorer file architecture and WebView2 registration are inventory evidence only. Runtime verification uses the [reference replay](../scripts/reference-smoke.md).
