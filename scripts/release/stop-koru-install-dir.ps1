# SPDX-License-Identifier: MPL-2.0
#
# Stops every process whose executable lives inside KORU_INSTALL_DIR, then
# waits until those processes have exited so Windows releases file locks before
# the installer overwrites or deletes binaries (koru-installer.nsi).
#
# Why Win32_Process (CIM) in addition to native 64-bit PowerShell: NSIS
# installers are 32-bit (WOW64), and under 32-bit PowerShell `(Get-Process).Path`
# returns $null for 64-bit Koru binaries (koru.exe, koru-agent.exe,
# koru-mcp.exe, koru-voice-worker.exe). `Get-CimInstance Win32_Process` reads
# `ExecutablePath` across the 32/64-bit boundary, and `Get-Process` serves as
# a fallback if WMI is unavailable (working whenever invoked through Sysnative).

$ErrorActionPreference = 'SilentlyContinue'

$rawDir = "$env:KORU_INSTALL_DIR".Trim()
if (-not $rawDir) { exit 0 }
$dir = $rawDir.TrimEnd('\') + '\'

function Get-ProcessesInInstallDir {
    $results = @()
    try {
        $cim = Get-CimInstance -ClassName Win32_Process -ErrorAction Stop | Where-Object {
            $_.ProcessId -ne $PID -and
            $_.ExecutablePath -and
            $_.ExecutablePath.StartsWith($dir, [StringComparison]::OrdinalIgnoreCase)
        }
        foreach ($p in @($cim)) {
            $results += [PSCustomObject]@{
                Id   = [int]$p.ProcessId
                Name = [string]$p.Name
            }
        }
        return $results
    } catch {
        # Fallback if CIM/WMI is unavailable on this machine.
        $procs = Get-Process -ErrorAction SilentlyContinue | Where-Object {
            $_.Id -ne $PID -and
            $_.Path -and
            $_.Path.StartsWith($dir, [StringComparison]::OrdinalIgnoreCase)
        }
        foreach ($p in @($procs)) {
            $results += [PSCustomObject]@{
                Id   = [int]$p.Id
                Name = [string]$p.ProcessName + '.exe'
            }
        }
        return $results
    }
}

# Phase 1: after `koru-agent.exe stop`, give koru.exe and koru-agent.exe up to
# 10 seconds to flush the Store and exit cleanly. Standalone services such as
# koru-mcp.exe (spawned by external AI assistants) do not exit on `stop`, so do
# not block the full grace period once koru.exe and koru-agent.exe are gone.
$graceDeadline = (Get-Date).AddSeconds(10)
while ((Get-Date) -lt $graceDeadline) {
    $running = @(Get-ProcessesInInstallDir)
    if ($running.Count -eq 0) { exit 0 }
    $graceful = @($running | Where-Object {
        $_.Name -ieq 'koru.exe' -or $_.Name -ieq 'koru-agent.exe'
    })
    if ($graceful.Count -eq 0) { break }
    Start-Sleep -Milliseconds 200
}

# Phase 2: force-stop every remaining process running from the install folder
# (koru-mcp.exe, workers, stuck windows) and wait until Windows actually tears
# them down and releases the executable image locks.
$forceDeadline = (Get-Date).AddSeconds(5)
$cleanPasses = 0
while ((Get-Date) -lt $forceDeadline) {
    $running = @(Get-ProcessesInInstallDir)
    if ($running.Count -eq 0) {
        $cleanPasses++
        if ($cleanPasses -ge 2) { exit 0 }
        Start-Sleep -Milliseconds 150
        continue
    }
    $cleanPasses = 0
    foreach ($p in $running) {
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
    }
    Start-Sleep -Milliseconds 150
}
