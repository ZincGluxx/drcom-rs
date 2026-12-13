# Sample a dedicated offline tray process. Never attach to an existing GUI.
[CmdletBinding()]
param(
    [string]$Executable = "$PSScriptRoot\..\target\x86_64-pc-windows-msvc\release\drcom-campus.exe",
    [ValidateRange(5, 86400)][int]$Seconds = 600,
    [string]$OutputPath = "$PSScriptRoot\..\target\tray-offline.json"
)
$ErrorActionPreference = 'Stop'
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class TrayWindowCheck {
    [StructLayout(LayoutKind.Sequential)]
    public struct Rect { public int left,top,right,bottom; }
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr hWnd, out Rect r);
    public static bool IsAppWindow(IntPtr hWnd) {
        Rect r;
        return GetClientRect(hWnd,out r) && r.right>200 && r.bottom>200;
    }
}
"@
$exe = (Resolve-Path -LiteralPath $Executable).Path
if (-not ([Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($exe)).Contains('DRCOM_GUI_ISOLATED'))) {
    throw 'Offline instrumentation is missing'
}
$start = [Diagnostics.ProcessStartInfo]::new($exe, '--tray')
$start.UseShellExecute = $false
$start.WindowStyle = [Diagnostics.ProcessWindowStyle]::Hidden
$start.EnvironmentVariables['DRCOM_GUI_ISOLATED'] = '1'
$start.EnvironmentVariables['DRCOM_INSTANCE_SUFFIX'] = [guid]::NewGuid().ToString('N')
$child = [Diagnostics.Process]::Start($start)
$signal = $null
try {
    for ($i = 0; $i -lt 100 -and !$signal; $i++) {
        if ($child.HasExited) { throw 'Tray process exited during startup' }
        [Threading.EventWaitHandle]::TryOpenExisting("Local\DrComCampus-Rust-Quit-$($child.Id)", [ref]$signal) | Out-Null
        if (!$signal) { Start-Sleep -Milliseconds 100 }
    }
    if (!$signal) { throw 'No clean shutdown event' }
    Start-Sleep -Seconds 5
    $child.Refresh()
    $initial = $child.TotalProcessorTime.TotalSeconds
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $samples = do {
        $child.Refresh()
        if ($child.HasExited) { throw 'Tray process exited' }
        if ($child.MainWindowHandle -ne [IntPtr]::Zero -and [TrayWindowCheck]::IsAppWindow($child.MainWindowHandle)) { throw ('Unexpected app window ' + $child.MainWindowTitle) }
        [pscustomobject]@{
            seconds = [math]::Round($timer.Elapsed.TotalSeconds, 3)
            private_bytes = $child.PrivateMemorySize64
            working_set = $child.WorkingSet64
            threads = $child.Threads.Count
            handles = $child.HandleCount
        }
        if ($timer.Elapsed.TotalSeconds -ge $Seconds) { break }
        Start-Sleep -Seconds 5
    } while ($true)
    $cpu = 100 * ($child.TotalProcessorTime.TotalSeconds - $initial) / $timer.Elapsed.TotalSeconds
    $report = [ordered]@{
        mode = 'isolated-offline-tray'
        sha256 = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash
        seconds = [math]::Round($timer.Elapsed.TotalSeconds, 3)
        cpu_percent_one_core = [math]::Round($cpu, 4)
        private_median_mib = [math]::Round(($samples.private_bytes | Sort-Object)[[math]::Floor($samples.Count/2)]/1MB, 3)
        samples = $samples
    }
    $report | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $OutputPath -Encoding utf8
    [pscustomobject]$report | Select-Object seconds, cpu_percent_one_core, private_median_mib
} finally {
    if ($signal) {
        [void]$signal.Set()
        $signal.Dispose()
        if (!$child.WaitForExit(10000)) { Write-Warning 'Offline test process did not acknowledge shutdown' }
    }
    $child.Dispose()
}
