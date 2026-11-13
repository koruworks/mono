# SPDX-License-Identifier: MPL-2.0

param(
    [ValidateSet("Start","Stop", "Status", "Build", "StartBoth", "StopBoth", "StatusBoth")]
    [string]$Action = "",

    [AllowEmptyString()]
    [string]$Root = "",

    [AllowEmptyString()]
    [string]$DeviceName = "",

    # Where koru.exe and koru-agent.exe are. Both roots run from this one
    # directory; nothing here builds into it (see the Build action).
    [AllowEmptyString()]
    [string]$BinDir = ""
)

# Two rooted Koru stacks side by side on one machine, as two devices, for
# hand-testing collaboration between them. Each stack is started and stopped by
# its root and by nothing else.
#
# Why this is not `koru.bat root` twice (docs: features/collaboration/notes/
# two-root-local.discovery.md, "What collides or is shared"):
#
# - root-stack.ps1 Start stops every koru.exe of this checkout before it
#   builds, so starting root B closes root A's window. This script never stops
#   a process by its image path or its name.
# - root-stack.ps1 passes --tray, which also registers global shortcuts. Two
#   rooted Agents and the owner's own Koru would then compete for one chord.
#   This script starts the Agent without --tray: no tray icon, no shortcut.
# - `koru.bat stop-all` stops every stack of this checkout, rooted or not.
#   Stop here closes only the windows whose --root is exactly this root and
#   then asks that root's own Agent to stop.
#
# The window is opened by the Agent (`koru-agent --root <root> open`), never
# started directly: a window the Agent did not launch does not get the
# workspace.migrate and workspace.destroy scopes (ADR-267).
#
# Dot-sourcing this file (`. .\scripts\dev\two-root.ps1`) defines the helper
# functions and runs nothing, rather than reaching the `exit` below and closing
# the session that dot-sourced it. two-root.tests.ps1 tests the pure helpers
# by lifting their definitions out of this file's syntax tree, without running
# any of it.
#
# ASCII only, like every .ps1 here: Windows PowerShell 5.1 reads a BOM-less
# file as ANSI.

$ErrorActionPreference = "Stop"

# ------------------------------------------------------------ pure helpers
#
# Nothing in this section reads a process, the environment or the disk, apart
# from GetFullPath, which only does string arithmetic against a base it is
# given.

# One spelling of a root, used for every comparison and handed unchanged to
# every process this script starts.
#
# **The spelling matters beyond comparison.** Koru derives each rooted pipe
# name from a digest of the root text (koru-ipc endpoint.rs `root_identity`:
# slashes and case are folded, but `..` and a trailing backslash are not), so
# Start and Stop must hand the Agent the same string. GetFullPath removes `.`
# and `..` and resolves a relative path against $Base; the trailing separator
# is removed except on a drive root; the verbatim `\\?\` prefix is dropped.
# Returns $null for an empty path, and for a relative path when no base is
# given: a relative root read out of another process's command line was
# relative to that process's directory, which this script cannot know.
function ConvertTo-NormalRoot([string] $Path, [string] $Base) {
    if ([string]::IsNullOrWhiteSpace($Path)) { return $null }
    $text = $Path.Trim().Replace('/', '\')
    if ($text.StartsWith('\\?\UNC\')) {
        $text = '\\' + $text.Substring(8)
    } elseif ($text.StartsWith('\\?\')) {
        $text = $text.Substring(4)
    }
    # A character no path may hold (a stray quote from a mangled command line)
    # makes the path unusable rather than an error.
    if ($text.IndexOfAny([System.IO.Path]::GetInvalidPathChars()) -ge 0) { return $null }
    try {
        if (-not [System.IO.Path]::IsPathRooted($text) -or $text -match '^[A-Za-z]:([^\\]|$)' -or
            ($text.StartsWith('\') -and -not $text.StartsWith('\\'))) {
            # Relative, drive-relative (`C:foo`) or rooted-on-the-current-drive
            # (`\foo`): only a caller-given base can make it absolute.
            if ([string]::IsNullOrWhiteSpace($Base)) { return $null }
            $text = [System.IO.Path]::Combine($Base, $text.TrimStart('\'))
        }
        $full = [System.IO.Path]::GetFullPath($text)
    } catch {
        return $null
    }
    if ($full.Length -gt 3 -and $full.EndsWith('\')) {
        $full = $full.TrimEnd('\')
    }
    return $full
}

# Exact, case-insensitive equality of two roots after normalization. A root
# that cannot be normalized equals nothing, so it can never select a process.
function Test-SameRoot([string] $Left, [string] $Right) {
    $a = ConvertTo-NormalRoot $Left $null
    $b = ConvertTo-NormalRoot $Right $null
    if ($null -eq $a -or $null -eq $b) { return $false }
    return [string]::Equals($a, $b, [System.StringComparison]::OrdinalIgnoreCase)
}

# Whether two different roots overlap as text: one is a leading substring of
# the other, case-insensitively. That covers a nested root (`a` and `a\b`) and
# a sibling that merely shares a prefix (`root-a` and `root-ab`). Equal roots
# are not "overlapping" here; that case is "already running".
function Test-RootOverlap([string] $Left, [string] $Right) {
    $a = ConvertTo-NormalRoot $Left $null
    $b = ConvertTo-NormalRoot $Right $null
    if ($null -eq $a -or $null -eq $b) { return $false }
    if ([string]::Equals($a, $b, [System.StringComparison]::OrdinalIgnoreCase)) { return $false }
    return $a.StartsWith($b, [System.StringComparison]::OrdinalIgnoreCase) -or
        $b.StartsWith($a, [System.StringComparison]::OrdinalIgnoreCase)
}

# Split a Windows command line into arguments the way the Microsoft C runtime
# (and CommandLineToArgvW) does, so a quoted `--root "C:\a b"` is one value:
#
# - The program name ends at the first whitespace outside quotes; quotes in it
#   only group, and backslashes are literal.
# - After it: whitespace outside quotes separates; 2n backslashes before a
#   quote are n backslashes and the quote toggles quoting; 2n+1 backslashes
#   before a quote are n backslashes and a literal quote; backslashes not
#   before a quote are literal; `""` inside quotes is a literal quote.
function Split-WindowsCommandLine([string] $CommandLine) {
    $result = New-Object System.Collections.Generic.List[string]
    if ([string]::IsNullOrEmpty($CommandLine)) { return ,$result.ToArray() }
    $text = $CommandLine
    $i = 0
    $n = $text.Length

    # Program name.
    $current = New-Object System.Text.StringBuilder
    $quoted = $false
    while ($i -lt $n) {
        $c = $text[$i]
        if ($c -eq '"') {
            $quoted = -not $quoted
        } elseif (-not $quoted -and ($c -eq ' ' -or $c -eq "`t")) {
            break
        } else {
            [void] $current.Append($c)
        }
        $i++
    }
    $result.Add($current.ToString())

    while ($true) {
        while ($i -lt $n -and ($text[$i] -eq ' ' -or $text[$i] -eq "`t")) { $i++ }
        if ($i -ge $n) { break }
        $current = New-Object System.Text.StringBuilder
        $quoted = $false
        while ($i -lt $n) {
            $c = $text[$i]
            if ($c -eq '\') {
                $slashes = 0
                while ($i -lt $n -and $text[$i] -eq '\') { $slashes++; $i++ }
                if ($i -lt $n -and $text[$i] -eq '"') {
                    [void] $current.Append([char]'\', [int][Math]::Floor($slashes / 2))
                    if ($slashes % 2 -eq 1) {
                        [void] $current.Append('"')
                        $i++
                    }
                    # An even count leaves the quote for the next pass, which
                    # toggles quoting.
                } else {
                    [void] $current.Append([char]'\', [int]$slashes)
                }
                continue
            }
            if ($c -eq '"') {
                if ($quoted -and ($i + 1) -lt $n -and $text[$i + 1] -eq '"') {
                    [void] $current.Append('"')
                    $i += 2
                    continue
                }
                $quoted = -not $quoted
                $i++
                continue
            }
            if (-not $quoted -and ($c -eq ' ' -or $c -eq "`t")) { break }
            [void] $current.Append($c)
            $i++
        }
        $result.Add($current.ToString())
    }
    return ,$result.ToArray()
}

# The value of the first `--root` in an argument list, in either spelling
# (`--root <path>` or `--root=<path>`), exactly as koru-workspace-host's
# `cli::root_from` reads it: the first one wins, and an empty value is no root.
# $null when there is none, which is what the owner's own, unrooted Koru has.
function Get-RootArgument([string[]] $Arguments) {
    if ($null -eq $Arguments) { return $null }
    for ($i = 1; $i -lt $Arguments.Count; $i++) {
        $arg = $Arguments[$i]
        if ($arg.StartsWith('--root=')) {
            $value = $arg.Substring(7)
            if ([string]::IsNullOrWhiteSpace($value)) { return $null }
            return $value
        }
        if ($arg -ceq '--root') {
            if (($i + 1) -ge $Arguments.Count) { return $null }
            $value = $Arguments[$i + 1]
            if ([string]::IsNullOrWhiteSpace($value)) { return $null }
            return $value
        }
    }
    return $null
}

# Whether a process command line names exactly $Root as its --root. This is
# the one test that selects a window to close.
function Test-CommandLineHasRoot([string] $CommandLine, [string] $Root) {
    if ([string]::IsNullOrWhiteSpace($CommandLine)) { return $false }
    $value = Get-RootArgument (Split-WindowsCommandLine $CommandLine)
    if ($null -eq $value) { return $false }
    return Test-SameRoot $value $Root
}

# Quote one argument for Start-Process, which joins its ArgumentList into a
# command line without quoting anything. A trailing backslash would escape the
# closing quote, so trailing backslashes are doubled (`C:\` is the case).
function ConvertTo-QuotedArgument([string] $Value) {
    $escaped = $Value -replace '(\\+)$', '$1$1'
    return '"' + $escaped.Replace('"', '\"') + '"'
}

# ---------------------------------------------------- dot-sourced: stop here
if ($MyInvocation.InvocationName -eq '.') { return }

# ------------------------------------------------------------- the actions

$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
if ([string]::IsNullOrWhiteSpace($BinDir)) {
    $BinDir = Join-Path $repo "target\debug"
}
$BinDir = ConvertTo-NormalRoot $BinDir $repo
if ($null -eq $BinDir) {
    [Console]::Error.WriteLine("[two-root] -BinDir is not a usable path")
    exit 2
}
$agent = Join-Path $BinDir "koru-agent.exe"
$app = Join-Path $BinDir "koru.exe"

$defaultRootA = Join-Path $repo "target\two-root\root-a"
$defaultRootB = Join-Path $repo "target\two-root\root-b"

# Cloud settings cleared for each started Agent, as root-stack.ps1 does with no
# .env.production: neither a stale shell value nor anything else may point a
# test device at a Koru Cloud.
$cloudNames = @("KORU_PUBLIC_API_ORIGIN", "KORU_PUBLIC_API_ISSUER", "KORU_PUBLIC_API_CREDENTIAL_ROLLOUT")

function Write-Usage {
    Write-Host "usage: two-root.ps1 -Action <action> [options]"
    Write-Host "  Start  -Root <path> -DeviceName <name>   start one rooted stack and its window"
    Write-Host "  Stop   -Root <path>                      close that root's windows, stop its Agent"
    Write-Host "  Status -Root <path>                      that root's Agent status"
    Write-Host "  StartBoth / StopBoth / StatusBoth        root-a as KORU-A and root-b as KORU-B"
    Write-Host "  Build                                    print the one build both roots run from"
    Write-Host "  -BinDir <dir>   where koru.exe and koru-agent.exe are (default target\debug)"
}

function Resolve-RequiredRoot([string] $Value) {
    if ([string]::IsNullOrWhiteSpace($Value)) {
        throw "-Root is required; this script never falls back to KORU_ROOT or the channel's own root"
    }
    # Relative to the repository, as root-stack.ps1 resolves it.
    $normal = ConvertTo-NormalRoot $Value $repo
    if ($null -eq $normal) { throw "not a usable root path: $Value" }
    if ($normal.Length -le 3) { throw "a drive root cannot be a Koru root: $normal" }
    return $normal
}

function Assert-Built {
    foreach ($exe in @($agent, $app)) {
        if (-not (Test-Path -LiteralPath $exe)) {
            throw "$exe is missing; run two-root.ps1 -Action Build for the build command"
        }
    }
}

# What `koru-agent --root <root> status` printed, or "" if it could not run.
# `status` exits 0 for "not running", so the text is the answer.
function Get-AgentStatus([string] $RootPath) {
    $previous = $ErrorActionPreference
    try {
        $ErrorActionPreference = "Continue"
        return (& $agent --root $RootPath status 2>$null | Out-String)
    } catch {
        return ""
    } finally {
        $ErrorActionPreference = $previous
    }
}

# Every running koru.exe / koru-agent.exe with a readable --root, as
# (ProcessId, Name, Root, Path). Read-only. A process whose command line is
# withheld (another user's, an elevated one) has no readable root and is
# omitted: it cannot be proved to belong to any root, so nothing here may act
# on it.
function Get-RootedKoruProcesses {
    $found = @()
    $candidates = @(Get-CimInstance Win32_Process -Filter "Name='koru.exe' OR Name='koru-agent.exe'" -ErrorAction SilentlyContinue)
    foreach ($process in $candidates) {
        $value = Get-RootArgument (Split-WindowsCommandLine $process.CommandLine)
        if ($null -eq $value) { continue }
        $normal = ConvertTo-NormalRoot $value $null
        if ($null -eq $normal) { continue }
        $found += [pscustomobject]@{
            ProcessId = [int] $process.ProcessId
            Name = $process.Name
            Root = $normal
            Path = $process.ExecutablePath
        }
    }
    return ,$found
}

function Start-RootStack([string] $RootValue, [string] $Name) {
    $rootPath = Resolve-RequiredRoot $RootValue
    if ([string]::IsNullOrWhiteSpace($Name)) {
        throw "-DeviceName is required (for example KORU-A); it is the label the other device sees"
    }
    Assert-Built

    # **No overlapping roots.** Stop matches by exact root, so overlap could
    # not make it close the wrong window; the refusal is about the data: a root
    # inside another root's folder is a store inside a store, and a sibling
    # that only shares a prefix is the one a by-hand `-like "*root*"` match
    # would confuse.
    foreach ($other in (Get-RootedKoruProcesses)) {
        if (Test-RootOverlap $rootPath $other.Root) {
            throw "refusing $rootPath : it overlaps the root of running $($other.Name) pid $($other.ProcessId) ($($other.Root)). Pick roots where neither path is a prefix of the other."
        }
    }

    $status = Get-AgentStatus $rootPath
    if ($status -match '(?m)^running, version ') {
        throw "a Koru Agent is already running for $rootPath; Stop it first (two-root.ps1 -Action Stop -Root `"$rootPath`")"
    }

    New-Item -ItemType Directory -Force -Path $rootPath | Out-Null
    if (Test-Path -LiteralPath (Join-Path $rootPath "agent\device.json")) {
        Write-Host "[two-root] $rootPath already has a device; its name was fixed at its first start and -DeviceName does not rename it"
    }
    foreach ($exe in @($agent, $app)) {
        $built = (Get-Item -LiteralPath $exe).LastWriteTime.ToString("yyyy-MM-dd HH:mm")
        Write-Host "[two-root] using $exe (built $built)"
    }

    # **The child's environment, not the caller's.** Start-Process copies this
    # process's environment into the Agent, and the Agent's workers and the
    # window it opens inherit it from there. Everything set here is put back in
    # the finally block, so dot-sourcing or calling this from a session leaves
    # that session as it was.
    $names = @("COMPUTERNAME", "KORU_TELEMETRY_ENABLED", "KORU_SYNC_DEBUG", "KORU_DICTIONARIES") + $cloudNames
    $saved = @{}
    foreach ($envName in $names) {
        $saved[$envName] = [Environment]::GetEnvironmentVariable($envName, "Process")
    }
    try {
        # The device label: koru-agent's device.rs reads COMPUTERNAME once, when
        # it mints <root>\agent\device.json at the root's first start.
        [Environment]::SetEnvironmentVariable("COMPUTERNAME", $Name, "Process")
        [Environment]::SetEnvironmentVariable("KORU_TELEMETRY_ENABLED", "0", "Process")
        # Dial and connect lines in <root>\store\logs\koru-agent.log.*.
        [Environment]::SetEnvironmentVariable("KORU_SYNC_DEBUG", "1", "Process")
        foreach ($envName in $cloudNames) {
            [Environment]::SetEnvironmentVariable($envName, $null, "Process")
        }
        # Share this checkout's dictionary cache, as root-stack.ps1 does, so a
        # fresh root does not download its own copy.
        $dictionaries = Join-Path $repo ".dev-data\dictionaries"
        if ([string]::IsNullOrWhiteSpace($saved["KORU_DICTIONARIES"]) -and
            (Test-Path -LiteralPath (Join-Path $dictionaries "manifest.toml"))) {
            [Environment]::SetEnvironmentVariable("KORU_DICTIONARIES", $dictionaries, "Process")
        }

        # No --tray: no tray icon and no global shortcuts, so neither root can
        # take a chord from the owner's own Koru.
        $agentProcess = Start-Process `
            -FilePath $agent `
            -ArgumentList @("--root", (ConvertTo-QuotedArgument $rootPath)) `
            -WorkingDirectory $repo `
            -WindowStyle Hidden `
            -PassThru
    } finally {
        foreach ($envName in $names) {
            [Environment]::SetEnvironmentVariable($envName, $saved[$envName], "Process")
        }
    }

    $agentReady = $false
    $gatewayReady = $false
    # Up to a minute: a root's first start mints its keys and creates its
    # databases, which a debug build does slowly.
    for ($attempt = 0; $attempt -lt 600; $attempt++) {
        Start-Sleep -Milliseconds 100
        $status = Get-AgentStatus $rootPath
        $agentReady = $status -match '(?m)^running, version '
        $gatewayReady = $status -match '(?m)^\s*gateway:\s+serving'
        if ($agentReady -and $gatewayReady) { break }
        if ($agentProcess.HasExited) { break }
    }
    if (-not $agentReady) {
        throw "the Koru Agent did not become ready for $rootPath (logs: $rootPath\store\logs)"
    }
    if (-not $gatewayReady) {
        throw "the Koru API Gateway did not become ready for $rootPath (logs: $rootPath\store\logs)"
    }
    Write-Host "[two-root] $Name ready on $rootPath, Agent pid $($agentProcess.Id)"
    Write-Host $status.TrimEnd()

    & $agent --root $rootPath open
    if ($LASTEXITCODE -ne 0) {
        throw "the Koru Agent could not open a window for $rootPath (exit $LASTEXITCODE)"
    }
    Write-Host "[two-root] asked the $Name Agent to open its window"
}

function Stop-RootStack([string] $RootValue) {
    $rootPath = Resolve-RequiredRoot $RootValue

    # **Windows first, by exact root.** Every koru.exe is enumerated, but one is
    # selected only when the --root on its own command line normalizes to
    # exactly $rootPath. Why this cannot touch the owner's own Koru: that
    # window has no --root (Get-RootArgument returns $null and Test-SameRoot
    # is false for $null), and a window of the other root, or of a test root
    # under %TEMP%, names a different path. Nothing is matched by name or image
    # path alone, and a process whose command line cannot be read is never
    # matched. The close is CloseMainWindow, the same request as clicking the
    # window's close button; nothing is force-killed.
    $windows = @(Get-CimInstance Win32_Process -Filter "Name='koru.exe'" -ErrorAction SilentlyContinue |
        Where-Object { Test-CommandLineHasRoot $_.CommandLine $rootPath })
    $unclosed = @()
    foreach ($window in $windows) {
        $process = Get-Process -Id $window.ProcessId -ErrorAction SilentlyContinue
        if ($null -eq $process) { continue }
        Write-Host "[two-root] closing window pid $($window.ProcessId) on $rootPath"
        [void] $process.CloseMainWindow()
    }
    foreach ($window in $windows) {
        $process = Get-Process -Id $window.ProcessId -ErrorAction SilentlyContinue
        if ($null -eq $process) { continue }
        if (-not $process.WaitForExit(10000)) {
            $unclosed += $window.ProcessId
            Write-Warning "window pid $($window.ProcessId) on $rootPath did not close within 10 s; close it by hand. Nothing is force-killed."
        }
    }
    if ($unclosed.Count -gt 0) {
        throw "stop incomplete for ${rootPath}: window(s) $($unclosed -join ', ') did not confirm closure; its Agent and saving services were left running. Finish saving or close the windows, then retry Stop."
    }

    # A close prompt or asynchronous save may still need the Store. Check the
    # exact-root windows again before stopping their service stack; failure to
    # verify closure must also leave that stack running.
    $remaining = @(Get-CimInstance Win32_Process -Filter "Name='koru.exe'" -ErrorAction Stop |
        Where-Object { Test-CommandLineHasRoot $_.CommandLine $rootPath })
    if ($remaining.Count -gt 0) {
        throw "stop incomplete for ${rootPath}: $($remaining.Count) window(s) remain open; its Agent and saving services were left running. Finish saving or close the windows, then retry Stop."
    }

    # **Then that root's Agent, by asking it.** `koru-agent --root <root> stop`
    # dials the Agent pipe whose name carries a digest of this root, so only
    # this root's Agent can answer; the owner's unrooted Agent binds the
    # unqualified name and the other root another digest. The Agent's Job
    # Object ends its gateway, sessions and delegate workers with it. An Agent
    # that is not running answers "not running", which is success.
    if (Test-Path -LiteralPath $agent) {
        $previous = $ErrorActionPreference
        try {
            $ErrorActionPreference = "Continue"
            $answer = (& $agent --root $rootPath stop 2>&1 | Out-String).TrimEnd()
            $code = $LASTEXITCODE
        } finally {
            $ErrorActionPreference = $previous
        }
        if ($answer) { Write-Host $answer }
        if ($code -ne 0) {
            throw "koru-agent stop for $rootPath exited $code"
        }
    } else {
        Write-Warning "$agent is missing, so the Agent for $rootPath could not be asked to stop"
    }
    Write-Host "[two-root] stopped $rootPath"
}

function Show-RootStatus([string] $RootValue) {
    $rootPath = Resolve-RequiredRoot $RootValue
    Assert-Built
    Write-Host "[two-root] $rootPath"
    Write-Host (Get-AgentStatus $rootPath).TrimEnd()
}

# **Printed, not run.** Building needs no Koru window of this checkout open
# (Windows locks the exe) and the machine's memory to itself; a script that
# built would have to stop windows first, which is exactly how root-stack.ps1
# closes the other root's window. Printing leaves the timing, and anything that
# has to be closed, to the person.
function Show-BuildCommand {
    $targetDir = Split-Path -Parent $BinDir
    $profileName = Split-Path -Leaf $BinDir
    Write-Host "Close every Koru window of this checkout and make sure no other cargo is running, then in Git Bash:"
    Write-Host ""
    $bashRepo = $repo -replace '\\', '/'
    $bashTarget = $targetDir -replace '\\', '/'
    $line = "cd `"$bashRepo`" && env -u KORU_PUBLIC_API_ORIGIN -u KORU_PUBLIC_API_ISSUER -u KORU_PUBLIC_API_CREDENTIAL_ROLLOUT CARGO_TARGET_DIR=`"$bashTarget`" CARGO_BUILD_JOBS=1 KORU_TELEMETRY_ENABLED=0"
    $sherpa = Join-Path $repo "target\sherpa-onnx-prebuilt"
    if (Test-Path -LiteralPath $sherpa) {
        $line += " SHERPA_ONNX_ARCHIVE_DIR=`"$($sherpa -replace '\\', '/')`""
    }
    if ($profileName -ieq "release") {
        $line += " cargo build --release -p koru -p koru-agent"
    } else {
        $line += " cargo build -p koru -p koru-agent"
        if ($profileName -ine "debug") {
            Write-Warning "-BinDir $BinDir is not <target>\debug; cargo writes a debug build to $targetDir\debug"
        }
    }
    Write-Host "  $line; echo `$? > target/two-root-build.exit"
    Write-Host ""
    Write-Host "The Cloud variables are unset because the build bakes them in (koru-env BAKED); clearing them at launch does not remove a baked value."
}

try {
    switch ($Action) {
        "Start" { Start-RootStack $Root $DeviceName }
        "Stop" { Stop-RootStack $Root }
        "Status" { Show-RootStatus $Root }
        "Build" { Show-BuildCommand }
        "StartBoth" {
            Start-RootStack $defaultRootA "KORU-A"
            Start-RootStack $defaultRootB "KORU-B"
        }
        "StopBoth" {
            # Both are attempted even when the first fails.
            $failure = $null
            foreach ($one in @($defaultRootB, $defaultRootA)) {
                try { Stop-RootStack $one } catch { $failure = $_; Write-Warning "$_" }
            }
            if ($null -ne $failure) { throw $failure }
        }
        "StatusBoth" {
            Show-RootStatus $defaultRootA
            Show-RootStatus $defaultRootB
        }
        default {
            Write-Usage
            exit 2
        }
    }
} catch {
    # Not Write-Error: under $ErrorActionPreference = "Stop" it would throw
    # again from inside this handler.
    [Console]::Error.WriteLine("[two-root] $_")
    exit 1
}
exit 0
