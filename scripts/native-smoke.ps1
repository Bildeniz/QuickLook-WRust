[CmdletBinding()]
param(
    [string]$Binary = (Join-Path $PSScriptRoot '../target/debug/quicklook-wrust.exe'),
    [string]$OutputDirectory = (Join-Path $PSScriptRoot '../artifacts/native-smoke')
)

$ErrorActionPreference = 'Stop'
$binaryPath = (Resolve-Path -LiteralPath $Binary).ProviderPath
$runName = [guid]::NewGuid().ToString('N')
$run = Join-Path ([IO.Path]::GetFullPath($OutputDirectory)) $runName
New-Item -Path $run -ItemType Directory -Force | Out-Null
$fixture = Join-Path $run 'Preview Türkçe with spaces.txt'
Set-Content -LiteralPath $fixture -Value @('QuickLook-WRust smoke fixture.', 'İstanbul') -Encoding utf8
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
        [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetWindowText(IntPtr window, StringBuilder text, int length);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string windowClass, string title);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern IntPtr SendMessageTimeout(
            IntPtr window, uint message, IntPtr parameter, StringBuilder text, uint flags, uint timeout, out IntPtr result);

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

        public static string ReadContent(IntPtr preview)
        {
            var edit = FindWindowEx(preview, IntPtr.Zero, "Edit", null);
            if (preview == IntPtr.Zero || edit == IntPtr.Zero) return String.Empty;
            var buffer = new StringBuilder(2048);
            IntPtr result;
            return SendMessageTimeout(edit, 0x000D, new IntPtr(buffer.Capacity), buffer, 2, 250, out result) == IntPtr.Zero
                ? String.Empty : buffer.ToString();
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
        Get-Content -LiteralPath $path | ForEach-Object { $_ | ConvertFrom-Json }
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

try {
    $hostProcess = Start-Process -FilePath $binaryPath -PassThru -WindowStyle Hidden -RedirectStandardError (Join-Path $run 'resident.stderr')
    Wait-Until -What 'resident readiness' -Condition { @(Get-Trace | Where-Object event -eq 'resident_ready').Count -gt 0 }
    Send-ResidentCommand -Arguments @('--invoke', ('"{0}"' -f $fixture))
    Wait-Until -What 'first preview content' -Condition { @(Get-Trace | Where-Object event -eq 'content_committed').Count -ge 1 }
    $preview = [QuickLookRustSmoke.WindowProbe]::Find($hostProcess.Id, [IO.Path]::GetFileName($fixture))
    if ($preview -eq [IntPtr]::Zero -or -not ([QuickLookRustSmoke.WindowProbe]::ReadContent($preview).Contains('İstanbul'))) {
        throw 'The native preview did not expose the expected Unicode content.'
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

    Set-Content -LiteralPath (Join-Path $run 'settings.json') -Value '{"schema_version":1,"show_tray":false,"auto_reload":true}' -Encoding utf8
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
    Send-ResidentCommand -Arguments @('--invoke', ('"{0}"' -f $dottedFolder))
    Wait-Until -What 'the directory with a blocked file suffix' -Condition { @(Get-Trace | Where-Object event -eq 'content_committed').Count -ge 5 }
    $folder = Get-Trace | Where-Object event -eq 'content_committed' | Select-Object -Last 1
    if ($folder.window -eq $pin.window) { throw 'A transient directory replaced the pinned preview.' }
    Send-ResidentCommand -Arguments @('--close')
    Wait-Until -What 'the transient directory close' -Condition {
        @(Get-Trace | Where-Object { $_.event -eq 'close_acknowledged' -and $_.window -eq $folder.window }).Count -ge 1
    }
    if (@(Get-Trace | Where-Object { $_.event -eq 'close_acknowledged' -and $_.window -eq $pin.window }).Count) {
        throw 'Closing the transient preview closed the pinned preview.'
    }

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
        dotted_directory_admission_verified = $true
        external_unicode_content_verified = $true
        simultaneous_start_verified = $true
        trace = (Join-Path $run 'preview-trace.jsonl')
    } | ConvertTo-Json
}
finally {
    if ($hostProcess -and -not $hostProcess.HasExited) { $hostProcess.Kill() }
    foreach ($process in $startupProcesses) { if (-not $process.HasExited) { $process.Kill() } }
    $env:QUICKLOOK_WRUST_DATA_DIR = $oldDirectory
    $env:QUICKLOOK_WRUST_TRACE = $oldTrace
}
