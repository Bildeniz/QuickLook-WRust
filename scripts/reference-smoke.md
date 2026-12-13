# QuickLook reference smoke replay

The harness verifies the pinned portable ZIP and prepares an initial Windows 11 x64 smoke corpus. It compares observations from two independent upstream runs and one Rust run. The generated support matrix records the proposed test environments and dependencies. Full platform support, viewer parity, and comparative timing and memory remain open. See the [reference identities](../agents.md#reference-and-evidence) and [benchmark protocol](../progress.md#paired-performance-benchmark).

## Prepare

Use PowerShell 7.2 or later. Supply the existing QuickLook **4.6.0** portable ZIP. The optional source input is the exact archived snapshot of QuickLook commit `cabea8c240788cc28d89c8b419271fd2d8770444` used for the static survey. [QuickLook 4.6.0 release](https://github.com/QL-Win/QuickLook/releases/tag/4.6.0)

```powershell
pwsh -File ./scripts/reference-smoke.ps1 `
  -ReferenceZip 'D:/reference/QuickLook-4.6.0.zip' `
  -OutputDirectory 'D:/reference/quicklook-smoke'
```

Omit `-OutputDirectory` to create a fresh temporary directory. An existing output directory must be empty. The script verifies the digest before reading the archive inventory. It creates `reference.json`, `fixtures.json`, ten small generated sample files, the case definitions, and three pending run forms. Preparation only performs local static checks and fixture generation.

Keep these inputs with each run. Expect identical fixture hashes on repeat preparation with matching environment and toolchain. A source revision recorded in `reference.json` identifies the comparison source. The separate release source and ZIP hash identify the binary used in runtime tests.

## Record and compare

1. Use a clean standard-user Windows VM or dedicated isolated interactive session with Explorer. Keep each application under test in its own run. Use the same Windows build, Explorer build, input fixture bytes, local storage class, display, locale, settings and dependency conditions. Record these in `environment`. Save proof for runtime dependencies that a particular case needs.
2. Run the pinned upstream through each case in `cases.json` twice from the same documented starting conditions. Use `upstream-a.json` and `upstream-b.json` for the observations. Give each run a distinct `runId`, record each Boolean check as `actual` and add evidence references from the run, such as time-stamped capture or trace filenames. Set `status` to `observed` when the collected evidence covers the case. Mark untested cases `pending` or `blocked` and record the reason separately.
3. Run the corresponding Rust package under matching conditions, and use the same protocol to fill `rust.json`. Set `artifactSha256` to the hash of the tested Rust distribution. The two upstream forms already identify the pinned ZIP.
4. Compare from the repository using the command below. The comparator flags pending evidence, upstream variability, source hypotheses that differ from observed behavior, and Rust behavior that differs from a stable upstream observation. A failed hypothesis calls for checking the evidence and revising the case definition in a new baseline, with the reason recorded.

```powershell
$runFolder = 'D:/reference/quicklook-smoke'
pwsh -File ./scripts/reference-smoke.ps1 `
  -FirstReferenceRun (Join-Path $runFolder 'upstream-a.json') `
  -SecondReferenceRun (Join-Path $runFolder 'upstream-b.json') `
  -CandidateRun (Join-Path $runFolder 'rust.json')
```

The comparator checks the supplied identities and observations. Preserve the underlying files, settings and captures for independent review. The initial smoke cases cover Explorer open/close, selection navigation, typing, Space hold, a Unicode filename and the basic synthetic content. Native ARM64, installer, Store, other providers, production codecs, full performance and long-running workloads need additional cases. Performance traces stay with the matching evidence in the [roadmap](../progress.md#windows-desktop-replay).
