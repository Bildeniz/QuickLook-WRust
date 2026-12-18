# Rusty Quicklook behavior comparison

P0-02 acceptance inventory. The first comparison covers QuickLook 4.6.0 portable and Rusty Quicklook x64 release (application code at `9a81e6d`) on Windows 11 Explorer. Both used their defaults. [Source observations](../agents.md#reference-and-evidence) from the pinned master revision are tracked separately from runtime evidence.

## Observed behavior

Each row links a [fixture case](../scripts/reference-smoke-cases.json) to its owning milestone. Both upstream runs and the Rust run showed the stated result. A match covers only the listed outcome. See [replay limits](../progress.md#p0-01b-evidence) and [open issues](../progress.md#preview-issues).

| Case | Input | Matched result | Owner and remaining gap |
|---|---|---|---|
| SEL-EXPLORER-01 | alpha.txt, Space, Escape | Visible text, Explorer focus, selection retained after close | P1-04, multiple tabs pending |
| SEL-EXPLORER-02 | alpha.txt to beta.txt | One preview shows beta | P2-01, rapid switching pending |
| INPUT-EDIT-01 | Rename alpha.txt | Space enters text without opening a preview | P1-03 |
| INPUT-HOLD-01 | Hold Space on alpha.txt | Opens during hold and closes on release in separate checks | P1-03, upstream differed after rename |
| PATH-UNICODE-01 | unicode-İ-ç.txt | Filename and Turkish text preserved | P1-06, upstream needed a retry |
| VIEWER-CODE-01 | sample.rs | Source shows sample function and 42 | P4-02, highlighting quality pending |
| VIEWER-IMAGE-01 | two-colors.bmp | Red left and blue right | P4-03, IMG-01 |
| VIEWER-PDF-01 | page.pdf | First page displays fixture text | P4-07, UI-01 |
| VIEWER-TABLE-01 | values.csv | Two columns with alpha 1 and beta 2 | P4-05, CSV-01 and CSV-02 |
| VIEWER-ARCHIVE-01 | members.zip | alpha.txt and nested/beta.txt visible | P4-04, tree expansion versus folder navigation |
| VIEWER-FOLDER-01 | sample-folder | Selected directory identified | P4-01 |
| VIEWER-FALLBACK-01 | unsupported.qlwfixture | File identified and host survived | P4-01, upstream displayed bytes as text and Rust displayed metadata |

## Built-in routing

The [catalog](../src/windows/viewers.rs) registers these IDs. The replay used default routing. Explicit disable and re-enable runs for each selectable viewer are pending under P3-02. A visible result alone does not prove the internal route. The file information provider is the registry fallback.

| Viewer | Default role | Evidence or next acceptance case | Owner |
|---|---|---|---|
| builtin.info | Fallback | VIEWER-FOLDER-01 and VIEWER-FALLBACK-01 | P4-01 |
| builtin.thumbnail | Registered | Confirm a shell thumbnail appears and cancellation releases the worker | P4-01 |
| builtin.text | Registered | VIEWER-CODE-01 | P4-02 |
| builtin.image | Registered | VIEWER-IMAGE-01 | P4-03 |
| builtin.archive | Registered | VIEWER-ARCHIVE-01 | P4-04 |
| builtin.table | Registered | VIEWER-TABLE-01 | P4-05 |
| builtin.web | Registered | Compare offline Markdown headings and sanitized HTML links | P4-06 |
| builtin.pdf | Registered | VIEWER-PDF-01, encrypted PDF currently has Rust-only evidence | P4-07 |
| builtin.media | Registered | Compare first frame and mute behavior for the same MP4 | P4-08 |
| builtin.mediainfo | Registered | Compare duration and codec metadata with playback disabled | P4-08 |

## Additional coverage

These are acceptance targets. Only the first section records paired desktop observations.

| Area | Evidence or gap | Acceptance case | Owner |
|---|---|---|---|
| Desktop | Provider implemented | Space previews the focused desktop item only | P1-04 |
| Everything 1.5 | Live provider pending | Selected result path matches preview | P1-05 |
| Common dialogs | Selection unavailable | Preview one selected file without submitting the dialog | P1-05 |
| Pin | Rust smoke | Pinned item survives a new selection | P2-03 |
| Always on top | Intentional default difference | New window stays above Explorer and honors saved opt-out | P2-03 |
| Reload | Rust smoke | File change refreshes only its owning window | P2-04 |
| Native discovery | [Registry tests](../progress.md#p3-verification) | Disabled ID is skipped and re-enabling restores selection | P3-02 |
| Native protocol | Wire tests | Reject stale generations and unsupported versions | P3-04 |
| Worker isolation | Sandbox tests | Deny host file access and recover from worker failure | P3-05 |
| Windows 10 x64 | Separate environment pending | Repeat Explorer cases on pinned build | P0-03 |
| Windows 11 ARM64 | Native host and device pending | Verify native process and selection architecture | P0-03 |
| Installer | Clean installation pending | Verify startup and upgrade without duplicate residents | P7-01 |
| Store | Package identity pending for Rust | Verify startup and Explorer activation after installation | P7-02 |

## Viewer activation cases

The [registry](../src/viewer.rs) filters disabled viewers before automatic dispatch and named selection. The [Windows catalog](../src/windows/viewers.rs) builds the reopen menu from available providers. These states describe the default profile. Each row belongs to P3-02. For every pending case, restore the override and require the named action to return on an eligible file.

| ID | Default | Disable case | Evidence |
|---|---|---|---|
| builtin.info | Mandatory | Fallback stays available for an unknown item | Reserved registry slot |
| builtin.text | Enabled | Text absent from automatic and named selection for a log file | Rust unit test |
| builtin.thumbnail | Enabled | No thumbnail selection for a design fixture | Pending |
| builtin.image | Enabled | No image selection for two-colors.bmp | Pending |
| builtin.archive | Enabled | No archive selection for members.zip | Pending |
| builtin.table | Enabled | No table selection for values.csv | Pending |
| builtin.web | Enabled | No document selection for a local HTML file | Pending |
| builtin.pdf | Enabled | Neither named nor signature selection for page.pdf | Pending |
| builtin.media | Enabled | No automatic playback for a WAV fixture | Pending |
| builtin.mediainfo | Manual | No metadata action on an eligible MP4 | Pending |

## Format and feature coverage

Run `python scripts/parity.py` from the checkout to create `artifacts/parity/routes.csv`. The script joins the [reference inventory](../agents.md#built-in-viewer-and-format-inventory) with declarations in the local tree. The CSV is a local view of the ledger. Its case key combines the family and input so that an archive listing never counts as an application package inspector. Keep the development reference and 4.6.0 replay distinct. Only rows with replay IDs have paired observations.

The first inventory has 323 format or behavior rows plus 302 syntax tokens. A candidate is a possible route. A missing dedicated route may still fall back to metadata, a thumbnail or plain text. A format can belong to several families. Do not sum rows to report a supported extension count. Media extensions are Rust MIME hints and the reference detects streams. Codec availability needs a real file.

Each generated case inherits the Windows 11 x64 scope above. Use the named input with a known marker and the following result as its acceptance criterion. Record the selected viewer, visible marker, close outcome and dependencies. For signature probes include a renamed valid file and a wrong-signature control. For selectable viewers the default is enabled unless overridden. For each ID, disable it and check both automatic matching and named reopen, then restore it and verify the original route. The mandatory info fallback remains available. Media information is manual. Override behavior is pending per-viewer runtime verification.

| Family | Accept when the preview shows | Current boundary |
|---|---|---|
| InfoPanel | Correct item name and type even after a renderer failure | Fallback |
| ThumbnailViewer | Known embedded thumbnail with correct orientation | Extraction depends on file contents |
| TextViewer | Expected Unicode line and formatting for the input | Special text conversions unverified |
| TextSyntax | Expected keyword and comment styles for the token | Generic text is insufficient evidence |
| ImageViewer | Known pixels, aspect ratio and frame order where animated | RAW previews can be embedded |
| ArchiveViewer | Both a root entry and a nested name without extraction | Signature checks apply to Thumbs.db and PAK |
| CsvViewer | Expected quoted fields and row count under the chosen delimiter | CSV-01 and CSV-02 open |
| MarkdownViewer | Rendered heading, code or diagram from the relevant dialect | Dialect coverage partial |
| HtmlViewer | Expected safe text and local assets with network policy enforced | URL and archive routes need separate evidence |
| PDFViewer | Expected page text, count and orientation | Encrypted route has Rust-only evidence |
| VideoViewer | First frame or audible test tone, seek and end-of-stream | Depends on codecs and mute state |
| MediaInfoViewer | Known duration and stream type without starting playback | Manual action |
| AppViewer | Package identifier, version and icon where supplied | P5-01 pending |
| BinaryViewer | Expected bytes and offsets in read-only hex | P5-02 pending |
| PEViewer | Expected machine type and sections | P5-02 pending |
| ELFViewer | Correct class and architecture after magic validation | P5-02 pending |
| CertViewer | Subject, issuer and expiry without exposing private keys | P5-03 pending |
| ShellViewer | Correct namespace identity for the supplied GUID | P5-04 pending, stable name CLSIDViewer |
| PrefetchViewer | Known executable name and run count | P5-04 pending |
| DbViewer | Expected read-only table and row values | P5-05 pending |
| DumpViewer | Known dump type and stream count | P5-06 pending |
| FontViewer | Fixture family name and sample glyphs | P5-07 pending |
| HelixViewer | Expected model geometry and camera rotation | P5-08 pending |
| MailViewer | Sender, subject and body without opening attachments | P5-09 pending |
| ChmViewer | Local topic title and navigation tree | P5-09 pending |
| OfficeViewer | Known first page, sheet or slide with provider identified | P5-10 pending |

## Host and shell backlog

Code indicates a Rust path exists. Pending means paired evidence is missing. Each row is a separate acceptance case in addition to the replay above. The [reference behaviors](../agents.md#activation-selection-and-keyboard) and [Rust controller](../src/windows/mod.rs) define the comparison.

| Case | State | Required result | Owner |
|---|---|---|---|
| Cold launch with path | Code | One resident opens the supplied Unicode path | P1-02 |
| Concurrent launch | Rust smoke | One owner receives the second launch | P1-02 |
| Modified Space | Code | Ordinary input stays with the foreground app | P1-03 |
| Enter | Code | Default handler opens once except in interactive controls | P1-03 |
| F5 | Code | Reload applies only to the current generation | P1-03 |
| F11 | Code | Restore returns the original bounds | P2-03 |
| Search edit | Pending | Typing leaves selection and preview untouched | P1-03 |
| Two Explorer windows | Pending | Only the triggering window supplies the path | P1-04 |
| Explorer tab switch | Pending | Reject the previous tab's late result | P1-04 |
| Everything legacy | Provider pending | Selection resolved without losing clipboard contents | P1-05 |
| Directory Opus | Provider pending | Resolve focused pane only | P1-05 |
| MultiCommander | Provider pending | Resolve active item in the focused pane | P1-05 |
| Internet Download Manager | Provider pending | Resolve selected completed local download | P1-05 |
| File Pilot | Provider pending | Preview selected file and preserve clipboard contents | P1-05 |
| DeskBox | Provider pending | Selected local item matches preview | P1-05 |
| Shortcut | Pending | Resolve target or report missing target safely | P1-06 |
| Offline cloud file | Pending | No silent download before explicit action | P1-06 |
| UNC | Pending | Close remains responsive on disconnect | P1-06 |
| Removable storage | Pending | Eject during load leaves no stale preview | P1-06 |
| Lock and resume | Code | Ignore selection from the prior session | P1-07 |
| Explorer restart | Code | Exactly one tray icon returns | P1-07 |
| Tray restart | Code | Old resident exits and one replacement remains | P1-07 |
| Startup registration | Code | Enable and remove one user registration | P1-07 |
| Update check | Partial | Distinguish offline, current and newer versions | P7-04 |
| Monitor change | Pending | Restore inside the correct work area at new DPI | P2-02 |
| Resize | Partial | Preserve manual dimensions and image ratio | P2-02 |
| Snap and maximize | Pending | Restore returns prior placement | P2-03 |
| Open With | Code | One chooser targets the current path | P2-03 |
| Copy path | Code | Clipboard contains the selected path with correct quoting | P2-03 |
| Share | Code | Owned dialog keeps the correct preview alive | P2-03 |
| Drag out | Pending | Drop resolves to the intended source item | P2-03 |
| Menu actions | Code | Discard callbacks after a selection change | P2-03 |
| Accessibility | Pending | Named controls and visible keyboard focus | P2-05 |
| Localization | Later | English fallback remains available | P2-05 |
| Settings migration | Pending | Invalid input preserves the last valid configuration | P7-03 |

## Local control and native extensions

[Local commands](../src/protocol.rs) and [native SDK](../docs/plugin-protocol.md) use Rusty Quicklook's own contracts. These cases verify behavior. No legacy plugin execution is in scope.

| Operation | State | Acceptance | Owner |
|---|---|---|---|
| Toggle | Code | Second request for the same path closes it | P1-02 |
| Invoke | Code | Display requested path even without shell selection | P1-02 |
| Switch | Code | Update an existing preview only | P1-02 |
| Close | Code | Acknowledge close and discard stale content | P2-01 |
| Reload | Code | Automatic routing resumes after explicit reopen | P3-02 |
| Fullscreen | Rust smoke | Two requests restore the original mode | P2-03 |
| Open | Code | Launch the current item once | P2-03 |
| Forget | Code | Detach the current preview from selection changes | P2-03 |
| Quit | Rust smoke | Exit cleanly and release ownership | P1-02 |
| Settings | Code | Open the correct configuration target | P2-04 |
| ReloadSettings | Code | Publish valid settings atomically | P2-04 |
| Initialize | Rust tests | Reject a failing viewer without losing fallback | P3-01 |
| Probe | Rust tests | Decline or error advances to next candidate | P3-01 |
| Priority | Rust tests | Stable winner for equal scores | P3-02 |
| Format override | Code | Removed extension stops matching | P3-02 |
| Prepare | Rust tests | Failure selects fallback once | P3-01 |
| Render | Rust tests | Commit only current window and generation | P3-03 |
| Reopen | Code | Reject disabled viewer ID | P3-02 |
| Navigate | Code | Reject invalid page or line target | P3-03 |
| Cancel | Rust tests | Late reply cannot replace live content | P3-04 |
| Cleanup | Rust tests | Release leases on close or timeout | P3-06 |
| Cache eviction | Rust tests | Changed source or sidecar invalidates old output | P3-06 |
| Native package preview | Pending | Display package identity before consent | P5-11 |
| Verify | Pending | Reject broken signatures before staging | P6-01 |
| Install | Pending | Commit one approved version atomically | P6-02 |
| Update | Pending | Pinned session keeps the previous version until close | P6-02 |
| Remove | Pending | New sessions cannot use a removed version | P6-02 |
| Manage | Pending | Display publisher, trust, version and enabled state | P6-03 |


## Preference cases

Each row names a separate acceptance case. Rust values come from [Settings](../src/settings.rs). A field in the schema does not imply an interactive control. A dash means no equivalent persisted field was found. The [reference settings](../agents.md#window-tray-availability-and-preferences) describe the source pin. The system theme is the Rust equivalent of Auto.

| Reference | Rust field and default | Acceptance or decision | Owner |
|---|---|---|---|
| ShowTrayIcon | show_tray true | Hide and restore without duplicate icons | P1-07 |
| UseTransparency | — | Opaque mode retains readable controls | P2-07 |
| WindowBackdrop | — | Unsupported effects fall back to solid surfaces | P2-07 |
| WindowBackgroundColor | — | Verify custom and automatic contrast | P2-07 |
| AppTheme | theme System | Switch light, dark and system modes | P2-07 |
| Topmost | topmost true | Intentional difference from upstream false, preserve opt-out | P2-03 |
| ShowInTaskbar | show_in_taskbar false | Toggle taskbar presence | P2-03 |
| ShowWindowTransition | show_transition true | Reduced motion suppresses transitions | P2-07 |
| AutoCloseHolding | close_on_space_hold true | Disabling keeps preview open on release | P1-03 |
| CloseOnLostFocus | close_on_lost_focus false | External activation closes only opted-in transient previews | P2-03 |
| ShowReload | show_reload false | Toggle command visibility | P2-04 |
| AutoReload | auto_reload false | One source change refreshes only its viewer | P2-04 |
| FocusWindowOnOpen | focus_on_open false | Preserve Explorer focus except intentional interactive views | P2-03 |
| UseExtensionAllowlist | allowlist_enabled false | Toggle enforcement without rewriting list | P1-06 |
| ExtensionAllowlist | extension_allowlist empty | Empty list permits all | P1-06 |
| ExtensionBlocklist | extension_blocklist insv | Reject blocked files regardless of case | P1-06 |
| DisableAutoUpdateCheck | — | Verify no network check when disabled | P7-04 |
| ProcessRenderMode | — | Document software fallback on unsupported hardware | P0-04 |
| LastUpdateTicks | — | Verify check throttling | P7-04 |
| TriedUnblock | — | Upstream internal marker, no state import | P7-03 |
| AppUserModelShortcutProvisioned | — | Verify one desktop identity after reinstall | P7-01 |
| UseColorProfile | — | Compare a tagged image against its display profile | P4-03 |
| UseNativeProvider | — | Establish decoder selection for supported inputs | P4-03 |
| RenderSvgWeb | — | Verify native SVG output without network access | P4-03 |
| PlantUMLOnlineConsented | — | External rendering stays off without explicit consent | P4-03 |
| LastCanvasTheme | — | Preserve contrast behind transparent images | P4-03 |
| ShouldLoop | — | Check end-of-stream behavior with looping enabled | P4-08 |
| VolumeDouble | — | Verify volume bounds and persistence | P4-08 |
| UseHardwareAcceleration | — | Record hardware availability and fallback | P4-08 |
| Rust muted autoplay | mute_videos true | Tray opt-out persists and changes next playback | P4-08 |
| CheckPreviewHandler | — | Report missing Office handler safely | P5-10 |
| AlwaysUnblockProtectedView | — | Preserve protected status during preview | P5-10 |
| ToggleTocKey | — | Verify outline shortcut and conflict handling | P4-06 |
| LastPreviewMode | — | Restore font specimen or glyph view | P5-07 |
| ShowLineNumbers | text.line_numbers true | Hide and restore line numbers | P4-02 |
| WordWrap | text.wrap true | Long line reflows on resize | P4-02 |
| UseFormatDetector | text.highlight true | Verify alias and syntax toggle independently | P4-02 |
| AllowDarkTheme | — | Check text contrast in both themes | P4-02 |
| FontFamily | — | Verify fallback for missing glyphs | P4-02 |
| FontSize | text.font_size 14 | Restore chosen size on next open | P4-02 |
| Rust schema | schema_version 1 | Reject incompatible revisions without data loss | P2-04 |
| Rust overrides | viewers empty | Independent enabled, priority and format changes | P3-02 |
| Rust trust | trusted_manifests empty | Modified manifest loses approval | P6-01 |

## Additional host and viewer commands

| Case | State | Acceptance | Owner |
|---|---|---|---|
| Blank selection | Code | No stale preview opens | P1-03 |
| Space auto-repeat | Rust tests | Key repeat does not create another preview | P1-03 |
| Stale focus | Rust tests | Ignore a hold release from another foreground window | P1-03 |
| Tray file chooser | Code | Selected local file opens in the transient slot | P1-07 |
| Tray version | Pending | Edition and build identity match the package | P1-07 |
| Open data folder | Pending | Open the active profile directory | P1-07 |
| Plugin gallery | Pending | External location opens only on request | P6-03 |
| Reload settings from tray | Code | Apply a valid configuration without restarting | P2-04 |
| Start pinned | Code | Pinned request leaves the transient slot available | P2-03 |
| Start topmost | Code | Requested window opens above normal windows | P2-03 |
| Minimize | Pending | Restore retains the original item | P2-03 |
| Close on error | Pending | Failed renderer leaves working close controls | P2-01 |
| Text search | Pending | Find moves to a matching visible line | P4-02 |
| Image zoom | Partial | Anchor stays stable after resizing | P4-03 |
| CSV search | CSV-01 | Ctrl+F targets the search field immediately | P4-05 |
| CSV selection | CSV-01 | Shift+Arrow extends the grid selection | P4-05 |
| PDF page navigation | Rust smoke | Page Up and Page Down update the counter within bounds | P4-07 |
| PDF password | Rust smoke | Wrong entry permits retry and Enter unlocks without external launch | P4-07 |
| PDF fit | Partial | Portrait and landscape pages fit the initial canvas | P4-07 |
| Media seek | Pending | Timestamp advances to the requested position | P4-08 |
| Media subtitles | Pending | Local subtitle appears at the expected timestamp | P4-08 |
| Media failure | Partial | Unsupported stream reports failure and metadata remains accessible | P4-08 |
| Worker update | Rust tests | Failed update closes the renderer and presents fallback content | P3-01 |
| Worker shutdown | Rust tests | Retire idle workers and discard callbacks after close | P3-06 |
| Plugin tooling | Pending | Validate and build both SDK examples | P6-04 |

## Distribution probes

Windows 11 x64 portable is the observed baseline. These rows supplement the desktop, Store and ARM64 cases above. Each run needs its own edition and architecture record. Cross-edition support remains unverified.

| Target | Missing evidence | Acceptance | Owner |
|---|---|---|---|
| Windows 10 x64 installer | Clean Windows 10 environment | Verify install, startup and file dialog selection | P7-01 |
| Windows 11 ARM64 installer | Native device and signed build | Verify install, native selection and rollback | P7-01 |
| x86 shell helper | Matched 32-bit dialog process | Record supported selection or explicit decline | P1-05 |
| Portable storage | Isolated writable and read-only folders | Resolve settings deterministically without corrupting user data | P2-04 |
| Per-user startup | Fresh user profile | Exactly one resident after sign-in | P1-07 |
| First launch | Fresh and returning profiles | Show the English tour once and permit reopening | P7-06 |
