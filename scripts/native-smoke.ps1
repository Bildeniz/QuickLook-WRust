[CmdletBinding()]
param(
    [string]$Binary = (Join-Path $PSScriptRoot '../target/debug/rusty-quicklook.exe'),
    [string]$OutputDirectory = (Join-Path $PSScriptRoot '../artifacts/native-smoke'),
    [string]$Worker,
    [switch]$Soak,
    [ValidateRange(0, 86400)]
    [int]$IdleSeconds = 1800
)

$ErrorActionPreference = 'Stop'
$binaryPath = (Resolve-Path -LiteralPath $Binary).ProviderPath
$runName = [guid]::NewGuid().ToString('N')
$run = Join-Path ([IO.Path]::GetFullPath($OutputDirectory)) $runName
New-Item -Path $run -ItemType Directory -Force | Out-Null
$fixture = Join-Path $run 'Preview Türkçe with spaces.txt'
Set-Content -LiteralPath $fixture -Value @('Rusty Quicklook smoke fixture.', 'İstanbul') -Encoding utf8
$dottedFolder = Join-Path $run 'Preview folder.insv'
New-Item -Path $dottedFolder -ItemType Directory | Out-Null
Set-Content -LiteralPath (Join-Path $run 'settings.json') -Value '{"schema_version":1,"show_tray":false}' -Encoding utf8

$oldDirectory = $env:QUICKLOOK_WRUST_DATA_DIR
$oldTrace = $env:QUICKLOOK_WRUST_TRACE
$env:QUICKLOOK_WRUST_DATA_DIR = $run
$env:QUICKLOOK_WRUST_TRACE = '1'
$hostProcess = $null
$startupProcesses = @()

if (-not ('QuickLookRustSmoke.WindowProbe' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;

namespace QuickLookRustSmoke
{
    public static class WindowProbe
    {
        private delegate bool WindowCallback(IntPtr window, IntPtr state);
        [DllImport("user32.dll")] private static extern bool EnumWindows(WindowCallback callback, IntPtr state);
        [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr window);
        [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
        [DllImport("user32.dll")] private static extern int GetWindowLongW(IntPtr window, int index);
        [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetWindowText(IntPtr window, StringBuilder text, int length);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string windowClass, string title);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern IntPtr SendMessageTimeout(
            IntPtr window, uint message, IntPtr parameter, StringBuilder text, uint flags, uint timeout, out IntPtr result);
        [DllImport("user32.dll", EntryPoint = "SendMessageTimeoutW")] private static extern IntPtr SendScalar(
            IntPtr window, uint message, IntPtr parameter, IntPtr data, uint flags, uint timeout, out IntPtr result);
        [DllImport("user32.dll")] private static extern IntPtr GetDlgItem(IntPtr parent, int id);
        [DllImport("user32.dll")] private static extern IntPtr GetDC(IntPtr window);
        [DllImport("user32.dll")] private static extern int ReleaseDC(IntPtr window, IntPtr dc);
        [DllImport("user32.dll")] private static extern bool GetClientRect(IntPtr window, out Rect bounds);
        [DllImport("user32.dll")] private static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int width, int height, uint flags);
        [DllImport("user32.dll")] private static extern uint GetDpiForWindow(IntPtr window);
        [DllImport("gdi32.dll")] private static extern uint GetPixel(IntPtr dc, int x, int y);
        [StructLayout(LayoutKind.Sequential)] private struct Rect { public int Left, Top, Right, Bottom; }

        [DllImport("user32.dll")] private static extern bool SystemParametersInfoW(uint action, uint param, out int value, uint flags);
        public static bool MotionEnabled() {
            int value;
            return SystemParametersInfoW(0x1042, 0, out value, 0) && value != 0;
        }
        public static int ArchiveRows(IntPtr window) {
            IntPtr result;
            var list = GetDlgItem(window, 50);
            return list != IntPtr.Zero && IsWindowVisible(list) &&
                SendScalar(list, 0x1004, IntPtr.Zero, IntPtr.Zero, 2, 500, out result) != IntPtr.Zero ? result.ToInt32() : -1;
        }
        public static uint ArtworkCenter(IntPtr preview)
        {
            var child = GetDlgItem(preview, 12);
            Rect bounds;
            if (child == IntPtr.Zero || !IsWindowVisible(child) || !GetClientRect(child, out bounds)) return uint.MaxValue;
            var dc = GetDC(child);
            if (dc == IntPtr.Zero) return uint.MaxValue;
            try { return GetPixel(dc, bounds.Right / 2, bounds.Bottom / 2); }
            finally { ReleaseDC(child, dc); }
        }

        public static void ResizePreview(IntPtr preview, int process, int width, int height)
        {
            uint owner;
            GetWindowThreadProcessId(preview, out owner);
            if (owner != (uint)process) throw new InvalidOperationException("Unexpected preview owner.");
            var scale = GetDpiForWindow(preview) / 96.0;
            const uint keepPositionAndFocus = 0x0002 | 0x0004 | 0x0010;
            if (!SetWindowPos(preview, IntPtr.Zero, 0, 0, (int)(scale * width), (int)(scale * height), keepPositionAndFocus))
                throw new InvalidOperationException("Failed to resize the preview.");
        }

        // Sample the displayed child without PrintWindow or forced painting. A
        // fresh paint would hide stale pixels copied from the previous size.
        public static bool HasCenteredRedSquare(IntPtr preview)
        {
            var child = GetDlgItem(preview, 12);
            Rect bounds;
            if (child == IntPtr.Zero || !IsWindowVisible(child) || !GetClientRect(child, out bounds)) return false;
            var w = bounds.Right;
            var h = bounds.Bottom;
            int edge = Math.Min(w, h), left = (w - edge) / 2, top = (h - edge) / 2;
            if (edge < 20) return false;
            var dc = GetDC(child);
            if (dc == IntPtr.Zero) return false;
            try {
                for (int row = 0; row < 9; row++) {
                    for (int col = 0; col < 9; col++) {
                        int x = 3 + (w - 7) * col / 8, y = 3 + (h - 7) * row / 8;
                        bool inside = x >= left && x < left + edge && y >= top && y < top + edge;
                        uint pixel = GetPixel(dc, x, y);
                        if (pixel == uint.MaxValue || (pixel == 0x0000ff) != inside) return false;
                    }
                }
                return true;
            } finally { ReleaseDC(child, dc); }
        }

        public static IntPtr Find(int process, string title)
        {
            IntPtr match = IntPtr.Zero;
            EnumWindows(delegate(IntPtr window, IntPtr state) {
                uint owner;
                GetWindowThreadProcessId(window, out owner);
                if (owner != (uint)process || !IsWindowVisible(window)) return true;
                var caption = new StringBuilder(1024);
                GetWindowText(window, caption, caption.Capacity);
                if (caption.ToString() != title) return true;
                match = window;
                return false;
            }, IntPtr.Zero);
            return match;
        }

        public static bool IsTopmost(IntPtr window)
        {
            const int GWL_EXSTYLE = -20, WS_EX_TOPMOST = 8;
            return (GetWindowLongW(window, GWL_EXSTYLE) & WS_EX_TOPMOST) != 0;
        }

        public static bool Above(IntPtr upper, IntPtr lower)
        {
            bool foundUpper = false, foundLower = false;
            EnumWindows(delegate(IntPtr window, IntPtr state) {
                if (window == upper) foundUpper = true;
                if (window == lower) foundLower = true;
                return !foundLower;
            }, IntPtr.Zero);
            return foundUpper && foundLower;
        }

        public static string ReadContent(IntPtr preview)
        {
            var edit = FindWindowEx(preview, IntPtr.Zero, "RICHEDIT50W", null);
            if (edit == IntPtr.Zero) edit = FindWindowEx(preview, IntPtr.Zero, "Edit", null);
            if (preview == IntPtr.Zero || edit == IntPtr.Zero) return String.Empty;
            var buffer = new StringBuilder(2048);
            IntPtr result;
            return SendMessageTimeout(edit, 0x000D, new IntPtr(buffer.Capacity), buffer, 2, 250, out result) == IntPtr.Zero
                ? String.Empty : buffer.ToString();
        }

        // Exercise the same command handler as More, without moving the user's mouse.
        public static void Command(IntPtr preview, int process, int command)
        {
            uint owner;
            GetWindowThreadProcessId(preview, out owner);
            if (owner != (uint)process) throw new InvalidOperationException("Unexpected preview owner.");
            IntPtr result;
            if (SendScalar(preview, 0x0111, new IntPtr(command), preview, 2, 500, out result) == IntPtr.Zero)
                throw new InvalidOperationException("The preview did not accept the viewer command.");
        }
        public static void InvokeViewerCommand(IntPtr preview, int process, int index)
        {
            Command(preview, process, 100 + index);
        }

        public static int CaretPosition(IntPtr preview)
        {
            var edit = FindWindowEx(preview, IntPtr.Zero, "RICHEDIT50W", null);
            if (edit == IntPtr.Zero) edit = FindWindowEx(preview, IntPtr.Zero, "Edit", null);
            IntPtr result;
            // EM_GETSEL returns the start offset in the low word for this short fixture.
            return edit != IntPtr.Zero && SendScalar(edit, 0x00B0, IntPtr.Zero, IntPtr.Zero, 2, 250, out result) != IntPtr.Zero
                ? (int)(result.ToInt64() & 0xffff) : -1;
        }
    }
}
'@
}

function Wait-Until {
    param([scriptblock]$Condition, [string]$What, [int]$Milliseconds = 5000)
    $stopwatch = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (& $Condition) { return }
        if ($hostProcess -and $hostProcess.HasExited) {
            throw "Resident process exited before $What with code $($hostProcess.ExitCode)."
        }
        Start-Sleep -Milliseconds 25
    } until ($stopwatch.ElapsedMilliseconds -ge $Milliseconds)
    throw "Timed out waiting for $What."
}

function Get-Trace {
    $path = Join-Path $run 'preview-trace.jsonl'
    if (Test-Path -LiteralPath $path) {
        # A poll can race the writer. Only a newline commits a complete JSON record.
        $snapshot = (Get-Content -LiteralPath $path -Raw) -join ''
        if (-not $snapshot) { return }
        $end = $snapshot.LastIndexOf("`n")
        if ($end -gt 0) {
            $snapshot.Substring(0, $end).Split("`n") | ForEach-Object { $_ | ConvertFrom-Json }
        }
    }
}

function Send-ResidentCommand {
    param([string[]]$Arguments)
    $client = Start-Process -FilePath $binaryPath -ArgumentList $Arguments -PassThru -WindowStyle Hidden -RedirectStandardError (Join-Path $run ('client-' + [guid]::NewGuid().ToString('N') + '.stderr'))
    if (-not $client.WaitForExit(6000)) {
        $client.Kill()
        throw 'A resident control command did not return.'
    }
    if ($client.ExitCode -ne 0) {
        throw "A resident control command failed with code $($client.ExitCode)."
    }
}

function Get-ResidentSample {
    $hostProcess.Refresh()
    [pscustomobject]@{
        private_bytes = $hostProcess.PrivateMemorySize64
        handles = $hostProcess.HandleCount
        threads = $hostProcess.Threads.Count
        cpu_ms = $hostProcess.TotalProcessorTime.TotalMilliseconds
    }
}

function Test-Archive {
    $file = Join-Path $run 'Example.zip'
    $zip = [IO.Compression.ZipFile]::Open($file, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($name in @('İstanbul/quoted "name".txt', 'İstanbul/data.csv', 'İstanbul/data.csv', 'README.txt','../outside')) {
            $stream = $zip.CreateEntry($name).Open()
            try { $stream.WriteByte(42) } finally { $stream.Dispose() }
        }
    } finally { $zip.Dispose() }
    Send-ResidentCommand -Arguments @('--invoke', ('"{0}"' -f $file))
    Wait-Until -What 'archive root' -Milliseconds 10000 -Condition {
        $window = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, 'Example.zip')
        [QuickLookRustSmoke.WindowProbe]::ArchiveRows($window) -eq 2
    }
    $window = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, 'Example.zip')
    [QuickLookRustSmoke.WindowProbe]::Command($window, $hostProcess.Id, 53)
    Wait-Until -What 'archive duplicate entries and parent' -Condition {
        [QuickLookRustSmoke.WindowProbe]::ArchiveRows($window) -eq 4
    }
    [QuickLookRustSmoke.WindowProbe]::Command($window, $hostProcess.Id, 51)
    Wait-Until -What 'archive parent' -Condition {
        [QuickLookRustSmoke.WindowProbe]::ArchiveRows($window) -eq 2
    }
    $broken = Join-Path $run 'Truncated.zip'
    [IO.File]::WriteAllBytes($broken, [byte[]](80,75,3,4))
    Send-ResidentCommand -Arguments @('--invoke', ('"{0}"' -f $broken))
    Wait-Until -What 'invalid archive recovery' -Milliseconds 10000 -Condition {
        $window = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, 'Truncated.zip')
        [QuickLookRustSmoke.WindowProbe]::ArchiveRows($window) -eq -1 -and
            [QuickLookRustSmoke.WindowProbe]::ReadContent($window).Contains('Archive is incomplete')
    }
    Send-ResidentCommand -Arguments @('--close')
}

function Test-Information {
    $tree = Join-Path $run 'Sample folder'
    $child = New-Item -Path (Join-Path $tree 'Nested') -ItemType Directory -Force
    $empty = Join-Path $tree 'Empty.txt'
    [IO.File]::WriteAllBytes($empty, [byte[]]@())
    $unknown = Join-Path $child.FullName 'Binary.data'
    [IO.File]::WriteAllBytes($unknown, [byte[]](0,1,2,3))
    $broken = Join-Path $run 'Broken.fig'
    [IO.File]::WriteAllBytes($broken, [byte[]](80,75,3,4))
    $missing = Join-Path $run 'Missing.data'
    foreach ($case in @(
        @{ path = $tree; expected = 'Contains: 2 files, 1 folder'; size = 'Size: 4 bytes' },
        @{ path = $empty; expected = 'Size: 0 bytes'; size = 'Modified: ' },
        @{ path = $unknown; expected = 'Kind: File'; size = 'Size: 4 bytes' },
        @{ path = $broken; expected = 'No thumbnail available.'; size = 'Size: 4 bytes' },
        @{ path = $missing; expected = 'no longer available'; size = '' }
    )) {
        Send-ResidentCommand -Arguments @('--invoke', ('"{0}"' -f $case.path))
        Wait-Until -What $case.expected -Milliseconds 10000 -Condition {
            $window = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, [IO.Path]::GetFileName($case.path))
            $body = [QuickLookRustSmoke.WindowProbe]::ReadContent($window)
            $body.Contains($case.expected) -and $body.Contains($case.size)
        }
    }
    # A generated design container with a solid red, 16 x 16 thumbnail.
    $design = Join-Path $run 'Preview.fig'
    $zip = [IO.Compression.ZipFile]::Open($design, [IO.Compression.ZipArchiveMode]::Create)
    try {
        $stream = $zip.CreateEntry('thumbnail.png').Open()
        try {
            $pixels = [Convert]::FromBase64String('iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAYAAAAf8/9hAAAAAXNSR0IArs4c6QAAAARnQU1BAACxjwv8YQUAAAAJcEhZcwAADsMAAA7DAcdvqGQAAAAdSURBVDhPY/jPwPCfEsyALkAqHjVg1IBRAwaLAQAwxP4Q7zYsrwAAAABJRU5ErkJggg==')
            $stream.Write($pixels, 0, $pixels.Length)
        } finally { $stream.Dispose() }
    } finally { $zip.Dispose() }
    $png = Join-Path $run 'Square.png'
    $svg = Join-Path $run 'Vector.svg'
    $invalid = Join-Path $run 'Invalid.jpg'
    [IO.File]::WriteAllBytes($png, $pixels)
    [IO.File]::WriteAllText($svg, '<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48"><rect width="48" height="48" fill="red"/></svg>')
    [IO.File]::WriteAllText($invalid, 'Not a JPEG')
    foreach ($path in @($png,$svg)) {
        Send-ResidentCommand -Arguments @('--invoke', ('"{0}"' -f $path))
        Wait-Until -What "decoded $path" -Milliseconds 10000 -Condition {
            $image = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, [IO.Path]::GetFileName($path))
            [QuickLookRustSmoke.WindowProbe]::HasCenteredRedSquare($image) -and
                [QuickLookRustSmoke.WindowProbe]::ReadContent($image).Contains('orientation')
        }
        $image = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, [IO.Path]::GetFileName($path))
        [QuickLookRustSmoke.WindowProbe]::ResizePreview($image, $hostProcess.Id, 950, 500)
        Wait-Until -What 'image canvas after resizing' -Condition {
            [QuickLookRustSmoke.WindowProbe]::HasCenteredRedSquare($image)
        }
        [QuickLookRustSmoke.WindowProbe]::Command($image, $hostProcess.Id, 14)
        Wait-Until -What 'image zoom' -Condition {
            -not [QuickLookRustSmoke.WindowProbe]::HasCenteredRedSquare($image)
        }
        [QuickLookRustSmoke.WindowProbe]::Command($image, $hostProcess.Id, 16)
        Wait-Until -What 'image fit' -Condition {
            [QuickLookRustSmoke.WindowProbe]::HasCenteredRedSquare($image)
        }
    }
    # Preserve file length and timestamp. Decoder reuse must follow actual bytes.
    $stamp = [IO.File]::GetLastWriteTimeUtc($svg)
    $original = [IO.File]::ReadAllText($svg)
    foreach ($color in @('tan','red')) {
        [IO.File]::WriteAllText($svg, $original.Replace('fill="red"', ('fill="{0}"' -f $color)))
        [IO.File]::SetLastWriteTimeUtc($svg, $stamp)
        Send-ResidentCommand -Arguments @('--reload')
        $expected = if ($color -eq 'tan') { 0x8cb4d2 } else { 0x0000ff }
        Wait-Until -What "updated SVG bytes ($color)" -Milliseconds 10000 -Condition {
            [QuickLookRustSmoke.WindowProbe]::ArtworkCenter($image) -eq $expected
        }
    }
    # Two 150 ms frames with red and blue palettes.
    $gif = Join-Path $run 'Motion.gif'
    [IO.File]::WriteAllBytes($gif, [Convert]::FromBase64String('R0lGODlhAQABAIAAAP8AAAAA/yH/C05FVFNDQVBFMi4wAwEAAAAh+QQADwAAACwAAAAAAQABAAACAkQBACH5BAAPAAAALAAAAAABAAEAAAICTAEAOw=='))
    Send-ResidentCommand -Arguments @('--invoke', ('"{0}"' -f $gif))
    Wait-Until -What 'animated GIF' -Milliseconds 10000 -Condition {
        $image = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, 'Motion.gif')
        [QuickLookRustSmoke.WindowProbe]::ReadContent($image).Contains('2 frames')
    }
    $image = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, 'Motion.gif')
    if (-not [QuickLookRustSmoke.WindowProbe]::MotionEnabled()) {
        [QuickLookRustSmoke.WindowProbe]::Command($image, $hostProcess.Id, 20)
    }
    foreach ($color in @(0x0000ff,0xff0000)) {
        Wait-Until -What "GIF pixel $color" -Condition {
            [QuickLookRustSmoke.WindowProbe]::ArtworkCenter($image) -eq $color
        }
    }
    [QuickLookRustSmoke.WindowProbe]::Command($image, $hostProcess.Id, 20)
    Start-Sleep -Milliseconds 50
    $paused = [QuickLookRustSmoke.WindowProbe]::ArtworkCenter($image)
    Start-Sleep -Milliseconds 180
    if ([QuickLookRustSmoke.WindowProbe]::ArtworkCenter($image) -ne $paused) { throw 'Animation did not pause.' }
    [QuickLookRustSmoke.WindowProbe]::Command($image, $hostProcess.Id, 20)
    Send-ResidentCommand -Arguments @('--invoke', ('"{0}"' -f $invalid))
    Wait-Until -What 'corrupt image fallback' -Milliseconds 10000 -Condition {
        $image = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, 'Invalid.jpg')
        [QuickLookRustSmoke.WindowProbe]::ReadContent($image).Contains('Image unavailable')
    }
    Send-ResidentCommand -Arguments @('--invoke', ('"{0}"' -f $design))
    Wait-Until -What 'a red embedded thumbnail' -Milliseconds 10000 -Condition {
        $window = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, 'Preview.fig')
        [QuickLookRustSmoke.WindowProbe]::ArtworkCenter($window) -eq 0x0000ff
    }
    $window = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, 'Preview.fig')
    foreach ($step in 1..24) {
        [QuickLookRustSmoke.WindowProbe]::ResizePreview($window, $hostProcess.Id, (710 + 11 * $step), (470 + 4 * $step))
        Start-Sleep -Milliseconds 12
    }
    foreach ($size in @(@(990,580), @(450,600), @(860,570), @(710,470))) {
        [QuickLookRustSmoke.WindowProbe]::ResizePreview($window, $hostProcess.Id, $size[0], $size[1])
        Wait-Until -What "a centered thumbnail at $($size[0]) x $($size[1])" -Milliseconds 1500 -Condition {
            [QuickLookRustSmoke.WindowProbe]::HasCenteredRedSquare($window)
        }
    }
    [QuickLookRustSmoke.WindowProbe]::Command($window, $hostProcess.Id, 17)
    Wait-Until -What 'the inverted cyan thumbnail' -Condition {
        [QuickLookRustSmoke.WindowProbe]::ArtworkCenter($window) -eq 0xffff00
    }
    Send-ResidentCommand -Arguments @('--close')
}

function Test-NativeWorker {
    $package = Join-Path $run 'Plugins/fixture.echo'
    New-Item -Path $package -ItemType Directory -Force | Out-Null
    $executable = Join-Path $package 'preview_worker.exe'
    Copy-Item -LiteralPath $Worker -Destination $executable
    $platform = switch ([Runtime.InteropServices.RuntimeInformation]::ProcessArchitecture.ToString()) {
        'X64' { 'x64' }
        'Arm64' { 'arm64' }
        default { throw 'Unsupported worker test architecture.' }
    }
    $entry = @{
        path = 'preview_worker.exe'
        sha256 = (Get-FileHash -LiteralPath $executable).Hash.ToLowerInvariant()
    }
    $manifest = @{
        schema_version = 1
        id = 'fixture.echo'
        version = '1.0.0'
        publisher = 'Test fixture'
        priority = 10
        formats = @('.fixture')
        protocol = @{ major = 1; min_minor = 0; max_minor = 0 }
        entry_points = @{ $platform = $entry }
    }
    $manifestPath = Join-Path $package 'manifest.json'
    $manifest | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $manifestPath -Encoding utf8NoBOM
    $inputPath = Join-Path $run 'Unicode test.fixture'
    [IO.File]::WriteAllText($inputPath, 'İstanbul')
    Send-ResidentCommand -Arguments @('--invoke', ('"{0}"' -f $inputPath))
    Wait-Until -What 'an unapproved worker being skipped' -Condition {
        $handle = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, [IO.Path]::GetFileName($inputPath))
        [QuickLookRustSmoke.WindowProbe]::ReadContent($handle) -eq 'İstanbul'
    }
    $handle = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, [IO.Path]::GetFileName($inputPath))
    $configuration = @{
        schema_version = 1
        show_tray = $false
        trusted_manifests = @{ 'fixture.echo' = (Get-FileHash -LiteralPath $manifestPath).Hash.ToLowerInvariant() }
    }
    $configuration | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $run 'settings.json') -Encoding utf8NoBOM
    Send-ResidentCommand -Arguments @('--reload-settings')
    Send-ResidentCommand -Arguments @('--reload')
    Wait-Until -What 'a verified worker result' -Milliseconds 10000 -Condition {
        [QuickLookRustSmoke.WindowProbe]::ReadContent($handle) -eq ("Worker preview" + [Environment]::NewLine + 'İstanbul')
    }
    # Enabled alternatives are Text and File information, followed by the worker action.
    [QuickLookRustSmoke.WindowProbe]::InvokeViewerCommand($handle, $hostProcess.Id, 2)
    Wait-Until -What 'the worker action moving the caret to line two' -Condition {
        [QuickLookRustSmoke.WindowProbe]::CaretPosition($handle) -eq ("Worker preview" + [Environment]::NewLine).Length
    }
    [QuickLookRustSmoke.WindowProbe]::InvokeViewerCommand($handle, $hostProcess.Id, 0)
    Wait-Until -What 'an explicit reopen with the built-in text viewer' -Condition {
        [QuickLookRustSmoke.WindowProbe]::ReadContent($handle) -eq 'İstanbul'
    }
    Send-ResidentCommand -Arguments @('--reload')
    Wait-Until -What 'automatic worker selection after a named reopen' -Milliseconds 10000 -Condition {
        [QuickLookRustSmoke.WindowProbe]::ReadContent($handle).Contains('Worker preview')
    }
    [IO.File]::AppendAllText($executable, 'changed')
    Send-ResidentCommand -Arguments @('--reload')
    Wait-Until -What 'fallback on worker hash mismatch' -Condition {
        [QuickLookRustSmoke.WindowProbe]::ReadContent($handle).Contains('Size: ')
    }
    Copy-Item -LiteralPath $Worker -Destination $executable -Force
    Send-ResidentCommand -Arguments @('--reload')
    Wait-Until -What 'worker recovery after replacement' -Milliseconds 10000 -Condition {
        [QuickLookRustSmoke.WindowProbe]::ReadContent($handle).Contains('Worker preview')
    }
    Send-ResidentCommand -Arguments @('--close')
}

function Test-ResidentRecovery {
    $idle = [Diagnostics.Stopwatch]::StartNew()
    $samples = @()
    do {
        if ($hostProcess.HasExited) { throw 'Resident exited during idle observation.' }
        $samples += Get-ResidentSample
        $remaining = $IdleSeconds - $idle.Elapsed.TotalSeconds
        if ($remaining -le 0) { break }
        Start-Sleep -Seconds ([Math]::Min(15.0, $remaining))
    } while ($true)
    $baseline = $samples[-1]
    $checks = @()
    $files = 0..7 | ForEach-Object { Join-Path $run "sample-$_.txt" }
    foreach ($index in 1..500) {
        $path = $files[$index % $files.Count]
        $expected = 'Sample {0:D4}' -f $index
        [IO.File]::WriteAllText($path, $expected)
        Send-ResidentCommand -Arguments @('--invoke', ('"{0}"' -f $path))
        Wait-Until -What "content $index" -Condition {
            $window = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, [IO.Path]::GetFileName($path))
            [QuickLookRustSmoke.WindowProbe]::ReadContent($window) -eq $expected
        }
        if ($index % 50 -eq 0) {
            Send-ResidentCommand -Arguments @('--close')
            $checks += Get-ResidentSample
        }
    }
    Start-Sleep -Seconds 5
    $end = Get-ResidentSample
    $growth = $end.private_bytes - $baseline.private_bytes
    $report = [pscustomobject]@{
        idle_seconds = $IdleSeconds
        idle_samples = $samples
        post_close_samples = $checks
        settled = $end
        private_bytes_delta = $growth
        navigations = 500
    }
    $report | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $run 'soak.json')
    if ($growth -gt [Math]::Max([double]16MB, $baseline.private_bytes * 0.10)) {
        throw 'Post-close private memory exceeds the recovery budget.'
    }
    return $report
}

try {
    $hostProcess = Start-Process -FilePath $binaryPath -PassThru -WindowStyle Hidden -RedirectStandardError (Join-Path $run 'resident.stderr')
    Wait-Until -What 'resident readiness' -Condition { @(Get-Trace | Where-Object event -eq 'resident_ready').Count -gt 0 }
    if ($Soak) {
        $report = Test-ResidentRecovery
        Send-ResidentCommand -Arguments @('--quit')
        if (-not $hostProcess.WaitForExit(6000) -or $hostProcess.ExitCode -ne 0) {
            throw 'The resident process did not shut down after the soak.'
        }
        [pscustomobject]@{
            result = 'passed'
            report = (Join-Path $run 'soak.json')
            navigations = $report.navigations
            baseline = $report.idle_samples[-1]
            settled = $report.settled
            private_bytes_delta = $report.private_bytes_delta
        } | ConvertTo-Json
        return
    }
    Send-ResidentCommand -Arguments @('--invoke', ('"{0}"' -f $fixture))
    Wait-Until -What 'first preview content' -Condition { @(Get-Trace | Where-Object event -eq 'content_committed').Count -ge 1 }
    $preview = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, [IO.Path]::GetFileName($fixture))
    if ($preview -eq [IntPtr]::Zero -or -not ([QuickLookRustSmoke.WindowProbe]::ReadContent($preview).Contains('İstanbul'))) {
        throw 'The native preview did not expose the expected Unicode content.'
    }
    if (-not [QuickLookRustSmoke.WindowProbe]::IsTopmost($preview) -or
        [QuickLookRustSmoke.WindowProbe]::GetForegroundWindow() -eq $preview) {
        throw 'The first preview must be topmost without taking keyboard focus.'
    }
    $hostProcess.Refresh()
    $firstPrivateBytes = $hostProcess.PrivateMemorySize64
    Send-ResidentCommand -Arguments @('--reload')
    Wait-Until -What 'reload content' -Condition { @(Get-Trace | Where-Object event -eq 'content_committed').Count -ge 2 }
    Send-ResidentCommand -Arguments @('--fullscreen')
    Send-ResidentCommand -Arguments @('--fullscreen')
    Send-ResidentCommand -Arguments @('--close')
    Wait-Until -What 'close acknowledgment' -Condition { @(Get-Trace | Where-Object event -eq 'close_acknowledged').Count -ge 1 }
    $hostProcess.Refresh()
    $closedPrivateBytes = $hostProcess.PrivateMemorySize64
    $records = @(Get-Trace | Where-Object event -eq 'content_committed')
    if ($records[0].window -ne $records[1].window -or $records[0].generation -ge $records[1].generation) {
        throw 'Reload did not advance the same preview window to a new generation.'
    }

    Set-Content -LiteralPath (Join-Path $run 'settings.json') -Value '{"schema_version":1,"show_tray":false,"auto_reload":true,"topmost":false}' -Encoding utf8
    Send-ResidentCommand -Arguments @('--reload-settings')
    Send-ResidentCommand -Arguments @(('"{0}"' -f $fixture), '--pin')
    Wait-Until -What 'pinned preview' -Condition { @(Get-Trace | Where-Object event -eq 'preview_pinned').Count -eq 1 }
    Wait-Until -What 'pinned preview content' -Condition { @(Get-Trace | Where-Object event -eq 'content_committed').Count -ge 3 }
    $pin = Get-Trace | Where-Object event -eq 'preview_pinned' | Select-Object -First 1
    Set-Content -LiteralPath $fixture -Value 'Changed content with a different byte count.' -Encoding utf8
    Wait-Until -What 'auto-reload of the pinned preview' -Condition {
        @(Get-Trace | Where-Object { $_.event -eq 'content_committed' -and $_.window -eq $pin.window -and $_.generation -gt $pin.generation }).Count -ge 1
    }
    $pinnedWindow = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, [IO.Path]::GetFileName($fixture))
    if (-not ([QuickLookRustSmoke.WindowProbe]::ReadContent($pinnedWindow).Contains('Changed content'))) {
        throw 'Auto reload did not update the native content control.'
    }
    if ([QuickLookRustSmoke.WindowProbe]::IsTopmost($pinnedWindow)) {
        throw 'An explicit topmost opt-out was ignored.'
    }
    Set-Content -LiteralPath (Join-Path $run 'settings.json') -Value '{"schema_version":1,"show_tray":false,"auto_reload":true,"topmost":true}' -Encoding utf8
    Send-ResidentCommand -Arguments @('--reload-settings')
    Wait-Until -What 'the pinned window adopting the enabled topmost preference' -Condition {
        [QuickLookRustSmoke.WindowProbe]::IsTopmost($pinnedWindow)
    }
    Send-ResidentCommand -Arguments @('--invoke', ('"{0}"' -f $dottedFolder))
    Wait-Until -What 'the directory with a blocked file suffix' -Condition { @(Get-Trace | Where-Object event -eq 'content_committed').Count -ge 5 }
    $folder = Get-Trace | Where-Object event -eq 'content_committed' | Select-Object -Last 1
    if ($folder.window -eq $pin.window) { throw 'A transient directory replaced the pinned preview.' }
    $transient = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, [IO.Path]::GetFileName($dottedFolder))
    if (-not [QuickLookRustSmoke.WindowProbe]::IsTopmost($transient) -or
        -not [QuickLookRustSmoke.WindowProbe]::Above($transient, $pinnedWindow)) {
        throw 'The new preview opened behind the pinned window.'
    }
    Send-ResidentCommand -Arguments @('--close')
    Wait-Until -What 'the transient directory close' -Condition {
        @(Get-Trace | Where-Object { $_.event -eq 'close_acknowledged' -and $_.window -eq $folder.window }).Count -ge 1
    }
    if (@(Get-Trace | Where-Object { $_.event -eq 'close_acknowledged' -and $_.window -eq $pin.window }).Count) {
        throw 'Closing the transient preview closed the pinned preview.'
    }
    $source = Join-Path $run 'Dockerfile'
    [IO.File]::WriteAllText($source, ("A" * 16384) + 'Second page İstanbul')
    Send-ResidentCommand -Arguments @('--invoke', ('"{0}"' -f $source))
    Wait-Until -What 'extensionless text page' -Condition {
        $h = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, 'Dockerfile')
        [QuickLookRustSmoke.WindowProbe]::ReadContent($h).Contains('AAAA')
    }
    $h = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, 'Dockerfile')
    [QuickLookRustSmoke.WindowProbe]::Command($h, $hostProcess.Id, 31)
    Wait-Until -What 'second Unicode page' -Condition {
        [QuickLookRustSmoke.WindowProbe]::ReadContent($h).Contains('Second page İstanbul')
    }
    [QuickLookRustSmoke.WindowProbe]::Command($h, $hostProcess.Id, 32)
    Wait-Until -What 'persisted wrap preference' -Condition {
        $false -eq (Get-Content -Raw -LiteralPath (Join-Path $run 'settings.json') | ConvertFrom-Json).text.wrap
    }
    [QuickLookRustSmoke.WindowProbe]::Command($h, $hostProcess.Id, 30)
    Wait-Until -What 'return to first page' -Condition {
        [QuickLookRustSmoke.WindowProbe]::ReadContent($h).Contains('AAAA')
    }
    Send-ResidentCommand -Arguments @('--close')
    Test-Archive
    Test-Information
    if ($Worker) { Test-NativeWorker }

    Send-ResidentCommand -Arguments @('--quit')
    if (-not $hostProcess.WaitForExit(6000) -or $hostProcess.ExitCode -ne 0) {
        throw 'The resident process did not shut down cleanly.'
    }

    $hostProcess = $null
    $startArguments = @('--invoke', ('"{0}"' -f $fixture))
    $startupProcesses += Start-Process -FilePath $binaryPath -ArgumentList $startArguments -WindowStyle Hidden -PassThru
    $startupProcesses += Start-Process -FilePath $binaryPath -ArgumentList $startArguments -WindowStyle Hidden -PassThru
    Wait-Until -What 'the simultaneous launch handoff' -Condition { @($startupProcesses | Where-Object HasExited).Count -ge 1 }
    $exited = @($startupProcesses | Where-Object HasExited)
    if ($exited.Count -ne 1 -or $exited[0].ExitCode -ne 0) {
        throw 'Concurrent startup did not elect one resident and one successful forwarding client.'
    }
    $hostProcess = $startupProcesses | Where-Object { -not $_.HasExited } | Select-Object -First 1
    Send-ResidentCommand -Arguments @('--quit')
    if (-not $hostProcess.WaitForExit(6000) -or $hostProcess.ExitCode -ne 0) {
        throw 'The elected resident did not shut down cleanly.'
    }
    [pscustomobject]@{
        result = 'passed'
        configuration = 'Isolated native CLI-to-preview smoke'
        build = $binaryPath
        os = [Environment]::OSVersion.VersionString
        first_content_from_load_us = $records[0].duration_us
        after_reload_from_load_us = $records[1].duration_us
        active_private_bytes = $firstPrivateBytes
        after_close_private_bytes = $closedPrivateBytes
        pinned_reload_and_isolation_verified = $true
        topmost_and_z_order_verified = $true
        dotted_directory_admission_verified = $true
        external_unicode_content_verified = $true
        metadata_and_thumbnail_verified = $true
        thumbnail_resize_verified = $true
        image_canvas_verified = $true
        archive_navigation_verified = $true
        simultaneous_start_verified = $true
        worker_round_trip_verified = [bool]$Worker
        trace = (Join-Path $run 'preview-trace.jsonl')
    } | ConvertTo-Json
}
finally {
    if ($hostProcess -and -not $hostProcess.HasExited) { $hostProcess.Kill() }
    foreach ($process in $startupProcesses) { if (-not $process.HasExited) { $process.Kill() } }
    $env:QUICKLOOK_WRUST_DATA_DIR = $oldDirectory
    $env:QUICKLOOK_WRUST_TRACE = $oldTrace
}
