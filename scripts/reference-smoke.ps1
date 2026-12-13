#Requires -Version 7.2
[CmdletBinding(DefaultParameterSetName = 'Prepare')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Prepare')]
    [string] $ReferenceZip,

    [Parameter(ParameterSetName = 'Prepare')]
    [string] $SourceZip,

    [Parameter(ParameterSetName = 'Prepare')]
    [string] $OutputDirectory,

    [Parameter(Mandatory, ParameterSetName = 'Compare')]
    [string] $FirstReferenceRun,

    [Parameter(Mandatory, ParameterSetName = 'Compare')]
    [string] $SecondReferenceRun,

    [Parameter(Mandatory, ParameterSetName = 'Compare')]
    [string] $CandidateRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$referenceHash = 'a0f6cf0bb06252ae6dd499dedd0939e68751b9ff9e38399d78b08a530cd6f975'
$sourceRevision = 'cabea8c240788cc28d89c8b419271fd2d8770444'
$sourceArchiveHash = 'a5b7118ba08ed98ebf78ef79f3098b63e3504fd53356d50a8cc3d771c2788650'
$caseFile = Join-Path $PSScriptRoot 'reference-smoke-cases.json'
$caseDefinition = Get-Content -LiteralPath $caseFile -Raw | ConvertFrom-Json -AsHashtable
$caseHash = (Get-FileHash -LiteralPath $caseFile -Algorithm SHA256).Hash.ToLowerInvariant()

function Write-JsonFile {
    param([string] $Path, $Value)

    ConvertTo-Json -InputObject $Value -Depth 15 | Set-Content -LiteralPath $Path -Encoding utf8NoBOM
}

function Get-VerifiedFile {
    param([string] $Path, [string] $ExpectedHash)

    $file = Get-Item -LiteralPath $Path
    if ($file -isnot [IO.FileInfo]) {
        throw "Expected a file at '$Path'."
    }
    $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($hash -cne $ExpectedHash) {
        throw "Digest mismatch for '$($file.Name)'. Expected $ExpectedHash, observed $hash."
    }
    [ordered]@{ name = $file.Name; path = $file.FullName; sha256 = $hash; bytes = $file.Length }
}

function Write-ImageFixture {
    param([string] $Path)

    # Sixteen-by-twelve, 24-bit BMP. Each row is aligned already.
    $width = 16
    $height = 12
    $pixelBytes = $width * $height * 3
    $writer = [IO.BinaryWriter]::new([IO.File]::Create($Path))
    try {
        $writer.Write([byte[]] (0x42, 0x4d))
        $writer.Write([int] (54 + $pixelBytes))
        $writer.Write([int] 0)
        $writer.Write([int] 54)
        $writer.Write([int] 40)
        $writer.Write([int] $width)
        $writer.Write([int] $height)
        $writer.Write([uint16] 1)
        $writer.Write([uint16] 24)
        $writer.Write([int] 0)
        $writer.Write([int] $pixelBytes)
        for ($field = 0; $field -lt 4; $field++) {
            $writer.Write([int] 0)
        }
        for ($row = 0; $row -lt $height; $row++) {
            for ($column = 0; $column -lt $width; $column++) {
                if ($column -lt ($width / 2)) {
                    $writer.Write([byte[]] (0, 0, 255))
                } else {
                    $writer.Write([byte[]] (255, 0, 0))
                }
            }
        }
    } finally {
        $writer.Dispose()
    }
}

function Write-PdfFixture {
    param([string] $Path)

    $content = "BT /F1 18 Tf 30 120 Td (QuickLook fixture PDF) Tj ET`n"
    $objects = @(
        '<< /Type /Catalog /Pages 2 0 R >>'
        '<< /Type /Pages /Kids [3 0 R] /Count 1 >>'
        '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 260 180] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>'
        '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>'
        "<< /Length $([Text.Encoding]::ASCII.GetByteCount($content)) >>`nstream`n$($content)endstream"
    )
    $document = [Text.StringBuilder]::new()
    $offsets = [Collections.Generic.List[int]]::new()
    [void] $document.Append("%PDF-1.4`n")
    for ($index = 0; $index -lt $objects.Count; $index++) {
        $offsets.Add($document.Length)
        [void] $document.Append("$($index + 1) 0 obj`n$($objects[$index])`nendobj`n")
    }
    $xref = $document.Length
    [void] $document.Append("xref`n0 6`n0000000000 65535 f `n")
    foreach ($offset in $offsets) {
        [void] $document.Append("$($offset.ToString('D10', [Globalization.CultureInfo]::InvariantCulture)) 00000 n `n")
    }
    [void] $document.Append("trailer`n<< /Size 6 /Root 1 0 R >>`nstartxref`n$xref`n%%EOF`n")
    [IO.File]::WriteAllText($Path, $document.ToString(), [Text.Encoding]::ASCII)
}

function Write-ArchiveFixture {
    param([string] $Path)

    $archive = [IO.Compression.ZipFile]::Open($Path, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($relativePath in 'alpha.txt', 'nested/beta.txt') {
            $entry = $archive.CreateEntry($relativePath, [IO.Compression.CompressionLevel]::NoCompression)
            $entry.LastWriteTime = [DateTimeOffset]::new(2020, 1, 1, 0, 0, 0, [TimeSpan]::Zero)
            $writer = [IO.StreamWriter]::new($entry.Open(), [Text.UTF8Encoding]::new($false))
            try {
                $writer.Write("fixture $relativePath`n")
            } finally {
                $writer.Dispose()
            }
        }
    } finally {
        $archive.Dispose()
    }
}

function Read-Recording {
    param([string] $Path, [string] $ExpectedRole)

    $run = Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json -AsHashtable
    if ($run['schemaVersion'] -ne 1 -or $run['role'] -cne $ExpectedRole -or $run['caseDefinitionSha256'] -cne $caseHash) {
        throw "Recording '$Path' has an unexpected schema, role or case definition."
    }
    if ($run['runId'] -isnot [string] -or [string]::IsNullOrWhiteSpace($run['runId'])) {
        throw "Recording '$Path' requires a unique run ID."
    }
    if ($run['artifactSha256'] -cnotmatch '^[a-f0-9]{64}$' -or $run['fixtureManifestSha256'] -cnotmatch '^[a-f0-9]{64}$') {
        throw "Recording '$Path' requires lowercase SHA-256 identities for the tested artifact and fixtures."
    }
    if ($ExpectedRole -eq 'upstream' -and $run['artifactSha256'] -cne $referenceHash) {
        throw "Recording '$Path' does not identify the pinned upstream ZIP."
    }
    $run
}

function Get-RecordIndex {
    param($Entries, [string] $Label)

    $index = @{}
    foreach ($entry in $Entries) {
        if ([string]::IsNullOrWhiteSpace($entry['id']) -or $index.ContainsKey($entry['id'])) {
            throw "The $Label contains a duplicate or empty ID."
        }
        $index.Add($entry['id'], $entry)
    }
    $index
}

if ($PSCmdlet.ParameterSetName -eq 'Compare') {
    $referenceA = Read-Recording $FirstReferenceRun 'upstream'
    $referenceB = Read-Recording $SecondReferenceRun 'upstream'
    $candidate = Read-Recording $CandidateRun 'rust'
    $runIds = @($referenceA['runId'], $referenceB['runId'], $candidate['runId'])
    if (@($runIds | Sort-Object -Unique -CaseSensitive).Count -ne 3) {
        throw 'Recordings must have distinct run IDs.'
    }
    if ($referenceA['fixtureManifestSha256'] -cne $referenceB['fixtureManifestSha256'] -or
        $referenceA['fixtureManifestSha256'] -cne $candidate['fixtureManifestSha256']) {
        throw 'All recordings must identify the same fixture manifest.'
    }
    foreach ($key in $caseDefinition['environmentFields']) {
        $value = $referenceA['environment'][$key]
        if ($value -isnot [string] -or [string]::IsNullOrWhiteSpace($value) -or
            $value -cne $referenceB['environment'][$key] -or $value -cne $candidate['environment'][$key]) {
            throw "All recordings must identify the same '$key' environment value."
        }
    }

    $upstreamACases = Get-RecordIndex $referenceA['cases'] 'first upstream case list'
    $upstreamBCases = Get-RecordIndex $referenceB['cases'] 'second upstream case list'
    $candidateCases = Get-RecordIndex $candidate['cases'] 'Rust case list'
    foreach ($index in $upstreamACases, $upstreamBCases, $candidateCases) {
        if ($index.Count -ne $caseDefinition['cases'].Count) {
            throw 'All recordings must contain exactly the specified case IDs.'
        }
    }
    $rows = foreach ($case in $caseDefinition['cases']) {
        $caseId = $case['id']
        $samples = @($upstreamACases[$caseId], $upstreamBCases[$caseId], $candidateCases[$caseId])
        if ($samples.Where({
            $null -eq $_ -or $_['status'] -cne 'observed' -or
            @($_['evidence'] | Where-Object { $_ -is [string] -and -not [string]::IsNullOrWhiteSpace($_) }).Count -eq 0
        }).Count -gt 0) {
            [pscustomobject]@{ Case = $caseId; Result = 'Missing evidence'; Check = '-' }
            continue
        }
        $sampleChecks = foreach ($sample in $samples) {
            Get-RecordIndex $sample['checks'] "$caseId check list"
        }
        foreach ($expectedCheck in $case['checks']) {
            $checkId = $expectedCheck['id']
            $values = @($sampleChecks | ForEach-Object {
                $check = $_[$checkId]
                if ($null -eq $check) { $null } else { $check['actual'] }
            })
            $result = if ($values.Count -ne 3 -or $values.Where({ $_ -isnot [bool] }).Count -gt 0) {
                'Missing boolean observation'
            } elseif ($values[0] -ne $values[1]) {
                'Unstable upstream'
            } elseif ($values[0] -ne $expectedCheck['expected']) {
                'Upstream differs from hypothesis'
            } elseif ($values[0] -ne $values[2]) {
                'Rust differs from upstream'
            } else {
                'Pass'
            }
            [pscustomobject]@{ Case = $caseId; Result = $result; Check = $checkId }
        }
    }
    $rows | Format-Table -AutoSize
    if (@($rows | Where-Object Result -NE 'Pass').Count -ne 0) {
        throw 'The reference smoke comparison has incomplete or differing observations.'
    }
    return
}

$upstreamZip = Get-VerifiedFile $ReferenceZip $referenceHash
$source = $null
if ($SourceZip) {
    $source = Get-VerifiedFile $SourceZip $sourceArchiveHash
}

$archive = [IO.Compression.ZipFile]::OpenRead($upstreamZip.path)
try {
    $entryNames = @($archive.Entries | ForEach-Object { $_.FullName.Replace('\', '/') })
    $requiredEntries = 'QuickLook.exe', 'QuickLook.Common.dll', 'QuickLook.Native32.dll', 'QuickLook.Native64.dll', 'portable.lock'
    foreach ($fileName in $requiredEntries) {
        if (@($entryNames | Where-Object { $_ -ceq $fileName }).Count -ne 1) {
            throw "Expected exactly one root entry for '$fileName'."
        }
    }
    $archiveFacts = [ordered]@{
        entries = $entryNames.Count
        verifiedRootEntries = $requiredEntries
        arm64HelperEntryPresent = $entryNames -ccontains 'QuickLook.NativeArm64.dll'
    }
} finally {
    $archive.Dispose()
}

if (-not $OutputDirectory) {
    $OutputDirectory = Join-Path ([IO.Path]::GetTempPath()) "quicklook-reference-smoke-$([Guid]::NewGuid().ToString('N'))"
}
$output = [IO.Path]::GetFullPath($OutputDirectory)
if (Test-Path -LiteralPath $output) {
    if (-not (Test-Path -LiteralPath $output -PathType Container) -or (Get-ChildItem -LiteralPath $output -Force | Select-Object -First 1)) {
        throw "Choose a new or empty output directory. '$output' already contains data."
    }
}
$fixtureRoot = [IO.Directory]::CreateDirectory((Join-Path $output 'fixtures')).FullName
$folder = [IO.Directory]::CreateDirectory((Join-Path $fixtureRoot 'sample-folder')).FullName
[IO.File]::WriteAllText((Join-Path $fixtureRoot 'alpha.txt'), "QuickLook fixture alpha`n")
[IO.File]::WriteAllText((Join-Path $fixtureRoot 'beta.txt'), "QuickLook fixture beta`n")
[IO.File]::WriteAllText((Join-Path $fixtureRoot 'unicode-İ-ç.txt'), "Türkçe QuickLook fixture`n")
[IO.File]::WriteAllText((Join-Path $fixtureRoot 'sample.rs'), "fn sample() -> u32 { 42 }`n")
[IO.File]::WriteAllText((Join-Path $fixtureRoot 'values.csv'), "name,count`nalpha,1`nbeta,2`n")
[IO.File]::WriteAllBytes((Join-Path $fixtureRoot 'unsupported.qlwfixture'), [byte[]] (0, 255, 1, 2, 3, 0))
[IO.File]::WriteAllText((Join-Path $folder 'file.txt'), "QuickLook folder fixture`n")
Write-ImageFixture (Join-Path $fixtureRoot 'two-colors.bmp')
Write-PdfFixture (Join-Path $fixtureRoot 'page.pdf')
Write-ArchiveFixture (Join-Path $fixtureRoot 'members.zip')

$fileFacts = @(Get-ChildItem -LiteralPath $fixtureRoot -File -Recurse | Sort-Object FullName -CaseSensitive -Culture 'en-US' | ForEach-Object {
    [ordered]@{
        relativePath = [IO.Path]::GetRelativePath($fixtureRoot, $_.FullName).Replace('\', '/')
        sha256 = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        bytes = $_.Length
    }
})
$manifestPath = Join-Path $output 'fixtures.json'
Write-JsonFile $manifestPath ([ordered]@{ schemaVersion = 1; files = $fileFacts })
$fixtureManifestHash = (Get-FileHash -LiteralPath $manifestPath -Algorithm SHA256).Hash.ToLowerInvariant()
Write-JsonFile (Join-Path $output 'reference.json') ([ordered]@{
    schemaVersion = 1
    evidence = 'static verification and prepared fixtures'
    runtimeObserved = $false
    sourceRevision = $sourceRevision
    sourceArchive = $source
    upstreamRelease = '4.6.0'
    upstreamReleaseSource = 'fa5e0c7244d935165816c33eb18d52293555ef2d'
    upstreamArchive = $upstreamZip
    archive = $archiveFacts
    caseDefinitionSha256 = $caseHash
    fixtureManifestSha256 = $fixtureManifestHash
    supportMatrix = $caseDefinition['supportMatrix']
})
Copy-Item -LiteralPath $caseFile -Destination (Join-Path $output 'cases.json')

$environment = [ordered]@{}
foreach ($key in $caseDefinition['environmentFields']) {
    $environment[$key] = $null
}
$pendingCases = @($caseDefinition['cases'] | ForEach-Object {
    [ordered]@{
        id = $_['id']
        status = 'pending'
        checks = @($_['checks'] | ForEach-Object { [ordered]@{ id = $_['id']; actual = $null } })
        evidence = @()
    }
})
$run = [ordered]@{
    schemaVersion = 1
    role = 'upstream'
    runId = $null
    artifactSha256 = $referenceHash
    caseDefinitionSha256 = $caseHash
    fixtureManifestSha256 = $fixtureManifestHash
    environment = $environment
    cases = $pendingCases
}
Write-JsonFile (Join-Path $output 'upstream-a.json') $run
Write-JsonFile (Join-Path $output 'upstream-b.json') $run
$run['role'] = 'rust'
$run['artifactSha256'] = $null
Write-JsonFile (Join-Path $output 'rust.json') $run
Write-Output "Prepared verified static evidence, $($fileFacts.Count) fixtures and pending observations in '$output'."
