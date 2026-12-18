# Rusty Quicklook behavior comparison

P0-02 working inventory. The first comparison covers QuickLook 4.6.0 portable and Rusty Quicklook x64 release (application code at `9a81e6d`) on Windows 11 Explorer. Both used their defaults. [Source observations](../agents.md#reference-and-evidence) from the pinned master revision are tracked separately from runtime evidence.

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
