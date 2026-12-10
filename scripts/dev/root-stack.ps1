# SPDX-License-Identifier: MPL-2.0

param(
    [ValidateSet("Start", "Stop", "Open")]
    [string]$Action = "Start",

    [AllowEmptyString()]
    [string]$Root = "",

    [ValidateSet("root", "root-open", "root-stop", "mcp-add")]
    [string]$LauncherCommand,
    [switch]$RegisterMcp,
    [switch]$ValidateOnly
)

# The shipped launcher deliberately does NOT mirror this script, and nobody
# should later "align" the two. What is below - start the Agent, wait for its
# supervised API Gateway, then ask that Agent to launch Koru - belongs in
# koru.exe, and
# it is already there: it dials the Agent, spawns one beside itself if nothing
# answers, waits a bounded three seconds, and degrades rather than dying. A
# package's koru.bat is four lines that hand the arguments to koru.exe and get
# out of the way.
#
# This one is orchestration in PowerShell precisely because it can be:
# $LASTEXITCODE says what happened and Start-Process can hide a
# console-subsystem debug binary. cmd.exe has neither, so the same shape written
# as a .bat would be a fixed sleep and a hope. It is a development tool for
# running an isolated stack on one root, not a preview of how Koru starts for a
# user.
#
# ASCII only, like every .ps1 here: Windows PowerShell 5.1 reads a BOM-less file
# as ANSI, and a UTF-8 dash arrives as three cp1252 characters, one of which is a
# curly quote that silently opens a string.
$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot 'mcp-registration.ps1')

# Parse before dotenv imports, setup, stopping processes, or resolving a root.
# A leading dash is always an option; use .\--mcp for a literal directory.
#
# root, root-open and root-stop take any number of roots, as separate
# arguments or joined by commas (`root .dev-data\a,.dev-data\b`; cmd.exe
# splits an unquoted comma into two arguments before this script sees them,
# and a quoted one arrives whole). mcp-add takes at most one name.
$roots = New-Object System.Collections.Generic.List[string]
try {
    $mcpName = 'koru'
    if ($LauncherCommand) {
        $pathSeen = $false
        $flagSeen = $false
        for ($index = 0; $index -lt [int]$env:ROOT_COMMAND_COUNT; $index++) {
            $value = [Environment]::GetEnvironmentVariable("ROOT_COMMAND_ARG_$index", 'Process')
            if ([string]::IsNullOrWhiteSpace($value)) { throw "${LauncherCommand}: empty argument." }
            if ($LauncherCommand -eq 'root' -and $value -eq '--mcp') {
                if ($flagSeen) { throw 'root: --mcp was supplied more than once.' }
                $RegisterMcp = $true
                $flagSeen = $true
            } elseif ($value.StartsWith('-')) {
                throw "${LauncherCommand}: unknown option '$value'."
            } elseif ($LauncherCommand -eq 'mcp-add') {
                if ($pathSeen) { throw 'mcp-add: takes at most one name.' }
                $mcpName = $value
                $pathSeen = $true
            } else {
                foreach ($part in $value.Split(',')) {
                    if ([string]::IsNullOrWhiteSpace($part)) { throw "${LauncherCommand}: empty root in '$value'." }
                    $roots.Add($part.Trim())
                }
            }
        }
        if ($roots.Count -eq 1) { $Root = $roots[0] }
        if ($RegisterMcp -and $roots.Count -gt 1) {
            throw 'root: --mcp registers one root; name a single root with it.'
        }
        switch ($LauncherCommand) {
            'root-open' { $Action = 'Open' }
            'root-stop' { $Action = 'Stop' }
            'mcp-add' { Assert-McpName $mcpName }
        }
    }
    if ($RegisterMcp -and $Action -ne 'Start') { throw '--RegisterMcp requires Start.' }
} catch {
    [Console]::Error.WriteLine("koru: $($_.Exception.Message)")
    exit 2
}
if ($ValidateOnly) { exit 0 }

function Import-DotenvFile([string] $Path, [string] $Label) {
    # Every name in the file, not a list this script keeps in step by hand.
    # The cherry-picking version is why a person who set a value once had it
    # last exactly as long as that terminal did.
    if (-not (Test-Path -LiteralPath $Path)) { return 0 }
    $count = 0
    foreach ($line in Get-Content -LiteralPath $Path) {
        $text = $line.Trim()
        if ($text.Length -eq 0 -or $text.StartsWith("#")) { continue }
        $split = $text.IndexOf("=")
        if ($split -lt 1) { continue }
        $name = $text.Substring(0, $split).Trim()
        if ($name -notmatch '^[A-Za-z_][A-Za-z0-9_]*$') { continue }
        $value = $text.Substring($split + 1).Trim()
        if ($value.Length -ge 2 -and
            (($value[0] -eq '"' -and $value[$value.Length - 1] -eq '"') -or
             ($value[0] -eq "'" -and $value[$value.Length - 1] -eq "'"))) {
            $value = $value.Substring(1, $value.Length - 2)
        }
        # **Anything already in this process wins.** A value typed in the shell
        # before launching is a deliberate one-off, and a file that overrode it
        # would make that impossible to do.
        #
        # **But a disagreement is announced.** Shell-wins is also how somebody
        # ends up on production with a localhost support URL: `setup-envs` and
        # a stray `set` both outlive the command that wrote them, and the file
        # then applies four of its five lines in silence. The override still
        # stands; it just stops being invisible. Identical values say nothing,
        # or every launch would carry noise nobody reads.
        $existing = [Environment]::GetEnvironmentVariable($name, "Process")
        if (-not [string]::IsNullOrWhiteSpace($existing)) {
            if ($existing -cne $value -and -not [string]::IsNullOrWhiteSpace($value)) {
                Write-Warning "This shell overrides $name : $existing (the file says $value). Open a new terminal to use the file."
            }
            continue
        }
        if (-not [string]::IsNullOrWhiteSpace($value)) {
            [Environment]::SetEnvironmentVariable($name, $value, "Process")
            $count = $count + 1
        }
    }
    if ($count -gt 0) { Write-Host "[Koru] ${Label}: $count settings" }
    return $count
}

function Use-SharedDevelopmentDictionaries([string] $Repo) {
    $configured = [Environment]::GetEnvironmentVariable("KORU_DICTIONARIES", "Process")
    if (-not [string]::IsNullOrWhiteSpace($configured)) {
        Write-Host "[Koru] spell dictionaries: configured by KORU_DICTIONARIES"
        return
    }

    # Channel roots isolate authored data and process rendezvous. Dictionaries
    # are immutable development resources, so every disposable root in this
    # worktree may read one ignored cache instead of downloading its own copy.
    $shared = Join-Path $Repo ".dev-data\dictionaries"
    $complete = (Test-Path -LiteralPath (Join-Path $shared "manifest.toml")) -and
        (Test-Path -LiteralPath (Join-Path $shared "en-US\dictionary.aff")) -and
        (Test-Path -LiteralPath (Join-Path $shared "en-US\dictionary.dic"))
    if ($complete) {
        [Environment]::SetEnvironmentVariable("KORU_DICTIONARIES", $shared, "Process")
        Write-Host "[Koru] spell dictionaries: shared worktree cache"
        return
    }

    Write-Warning "Spell check has no development dictionaries. Run: powershell -NoProfile -ExecutionPolicy Bypass -File scripts\setup\fetch-dictionaries.ps1 -Dest .dev-data\dictionaries"
}

# What `koru-agent status` printed, or an empty string if it could not be run.
#
# **Read rather than exit-coded.** `koru-agent status` answers "koru-agent is
# not running" and exits 0, because not running is an answer rather than a
# failure - so an exit code says only that the executable started. The two
# readiness questions below are answered from the text.
function Get-AgentStatus([string] $Executable, [string] $RootPath) {
    $previous = $ErrorActionPreference
    try {
        $ErrorActionPreference = "Continue"
        return (& $Executable --root $RootPath status 2>$null | Out-String)
    } catch {
        return ""
    } finally {
        $ErrorActionPreference = $previous
    }
}

function Invoke-NativeBestEffort([string] $Executable, [string[]] $Arguments) {
    # Exact-root stop is idempotent: an Agent that is not running answers
    # "not running" and succeeds. Only the explicit Stop action calls this.
    $previous = $ErrorActionPreference
    try {
        $ErrorActionPreference = "Continue"
        & $Executable @Arguments *> $null
    } catch {
        # There may be nothing left to answer; the operation is already done.
    } finally {
        $ErrorActionPreference = $previous
    }
}
# Opening another root must not terminate the copies already using these files.
# Match executable paths, because installed builds and other worktrees coexist.
function Test-RootBinariesInUse([string[]] $Executables) {
    foreach ($executable in $Executables) {
        $target = [System.IO.Path]::GetFullPath($executable)
        $name = [System.IO.Path]::GetFileNameWithoutExtension($target)
        foreach ($process in @(Get-Process -Name $name -ErrorAction SilentlyContinue)) {
            try {
                $candidate = $process.Path
                # An inaccessible same-name image cannot be proved safe to replace.
                if ([string]::IsNullOrWhiteSpace($candidate)) { return $true }
                if ([string]::Equals([System.IO.Path]::GetFullPath($candidate), $target,
                    [System.StringComparison]::OrdinalIgnoreCase)) { return $true }
            } catch { return $true }
        }
    }
    return $false
}

function Build-RootBinaries([string] $Repo, [string[]] $Executables) {
    if (Test-RootBinariesInUse $Executables) {
        foreach ($executable in $Executables) {
            if (-not (Test-Path -LiteralPath $executable)) {
                throw "Koru is running but a required binary is missing: $executable. Close the copies using this checkout before rebuilding. No process was stopped."
            }
        }
        Write-Host "[Koru] using existing debug binaries; running Koru processes are left alone"
        Write-Host "[Koru] to apply code changes, close this checkout's copies and run root again"
        return
    }
    # A plain test build can replace the reader with one without recognition.
    # koru.bat has verified and extracted the pinned shared ONNX Runtime archive.
    if (-not $env:ORT_LIB_PATH) {
        $env:ORT_LIB_PATH = Join-Path $Repo "third-party\sherpa-onnx\1.13.6\sherpa-onnx-v1.13.6-win-x64-static-MT-Release-no-tts-lib\lib"
    }
    & cargo build --target-dir (Split-Path -Parent $bin) -p koru-agent -p koru -p koru-mcp -p koru-read-worker --features koru-read-worker/recognition
    if ($LASTEXITCODE -ne 0) {
        throw "the root stack did not build. If a copy started during the build, close it before retrying, or use root-open with the existing binaries. No process was stopped."
    }
}

$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)

# **Several roots: build once, then each root in a process of its own.** A
# child runs this script for one root (root-open for a start, so it never
# builds again), which keeps one root's `.env.local` out of the next root's
# environment: the dotenv rule above lets anything already in the process
# win, so a second root in this process would inherit the first one's values.
# One root that fails does not stop the others; the exit code says some did.
if ($roots.Count -gt 1) {
    Push-Location -LiteralPath $repo
    try {
        $bin = Get-DevelopmentBin $repo
        if ($Action -eq 'Start') {
            $desktopPath = Join-Path $repo ".env.production"
            if (Test-Path -LiteralPath $desktopPath) {
                Import-DotenvFile $desktopPath "desktop settings" | Out-Null
            }
            Build-RootBinaries $repo @(
                (Join-Path $bin "koru.exe"),
                (Join-Path $bin "koru-agent.exe"),
                (Join-Path $bin "koru-read-worker.exe"),
                (Join-Path $bin "koru-mcp.exe"))
        }
    } catch {
        Write-Error $_
        exit 1
    } finally {
        Pop-Location
    }
    $child = if ($Action -eq 'Stop') { 'root-stop' } else { 'root-open' }
    $failed = @()
    foreach ($one in $roots) {
        Write-Host ""
        Write-Host "[Koru] ${child}: $one"
        [Environment]::SetEnvironmentVariable('ROOT_COMMAND_COUNT', '1', 'Process')
        [Environment]::SetEnvironmentVariable('ROOT_COMMAND_ARG_0', $one, 'Process')
        & powershell -NoProfile -ExecutionPolicy Bypass -File $PSCommandPath -LauncherCommand $child
        if ($LASTEXITCODE -ne 0) { $failed += $one }
    }
    if ($failed.Count -gt 0) {
        [Console]::Error.WriteLine("koru: ${LauncherCommand} did not finish for: $($failed -join ', ')")
        exit 1
    }
    exit 0
}

Push-Location -LiteralPath $repo
try {
    if ($RegisterMcp) { $mcpName = Get-BranchMcpName $repo }
    $bin = Get-DevelopmentBin $repo
    $bridge = Join-Path $bin 'koru-mcp.exe'
    if ($LauncherCommand -eq 'mcp-add') {
        $registrationRoot = $env:KORU_ROOT
        if (-not [string]::IsNullOrWhiteSpace($registrationRoot)) {
            $registrationRoot = [IO.Path]::GetFullPath($registrationRoot)
        }
        & (Join-Path $PSScriptRoot 'stop-exact-exe.ps1') -ExecutablePath @($bridge)
        & cargo build --target-dir (Split-Path -Parent $bin) -p koru-mcp
        if ($LASTEXITCODE -ne 0) { throw 'the MCP bridge did not build; nothing was registered.' }
        Register-McpBridge $mcpName $bridge $registrationRoot
        exit 0
    }
    if ([string]::IsNullOrWhiteSpace($Root)) {
        if (-not [string]::IsNullOrWhiteSpace($env:KORU_ROOT)) {
            $Root = $env:KORU_ROOT
        } else {
            $Root = Join-Path $repo ".dev-data\root-mode"
        }
    }
    # Resolve once and hand the exact same spelling to every process.
    # Endpoint isolation hashes the text, so equivalent-looking spellings are
    # intentionally not allowed to drift between launches.
    $Root = [System.IO.Path]::GetFullPath($Root)
    $agent = Join-Path $bin "koru-agent.exe"
    $app = Join-Path $bin "koru.exe"
    $reader = Join-Path $bin "koru-read-worker.exe"

    # **One ask, because there is one process to ask.** The API Gateway and the
    # session host are roles of koru-agent.exe now, supervised children ended by
    # the Agent's Job Object, so stopping the Agent stops the stack. There is no
    # second executable left to ask, and no `koru-api-gateway.exe` to ask it of.
    function Stop-RootServices {
        if (Test-Path -LiteralPath $agent) {
            Invoke-NativeBestEffort $agent @("--root", $Root, "stop")
        }
    }

    function Normalize-RootPath([string] $Path) {
        if ([string]::IsNullOrWhiteSpace($Path)) { return $null }
        try {
            $full = [System.IO.Path]::GetFullPath($Path)
            if ($full.Length -gt 3) { $full = $full.TrimEnd('\', '/') }
            return $full
        } catch {
            return $null
        }
    }

    function Split-WindowsCommandLine([string] $CommandLine) {
        $tokens = New-Object System.Collections.Generic.List[string]
        if ([string]::IsNullOrWhiteSpace($CommandLine)) { return @() }
        $length = $CommandLine.Length
        $index = 0
        while ($index -lt $length) {
            while ($index -lt $length -and [char]::IsWhiteSpace($CommandLine[$index])) {
                $index++
            }
            if ($index -ge $length) { break }
            $builder = New-Object System.Text.StringBuilder
            $inQuotes = $false
            while ($index -lt $length) {
                $ch = $CommandLine[$index]
                if ($ch -eq '\') {
                    $slashes = 0
                    while ($index -lt $length -and $CommandLine[$index] -eq '\') {
                        $slashes++
                        $index++
                    }
                    if ($index -lt $length -and $CommandLine[$index] -eq '"') {
                        if ($slashes -ge 2) {
                            [void] $builder.Append('\', [int][Math]::Floor($slashes / 2))
                        }
                        if (($slashes % 2) -eq 1) {
                            [void] $builder.Append('"')
                        } else {
                            $inQuotes = -not $inQuotes
                        }
                        $index++
                    } else {
                        [void] $builder.Append('\', $slashes)
                    }
                } elseif ($ch -eq '"') {
                    $inQuotes = -not $inQuotes
                    $index++
                } elseif (-not $inQuotes -and [char]::IsWhiteSpace($ch)) {
                    break
                } else {
                    [void] $builder.Append($ch)
                    $index++
                }
            }
            $tokens.Add($builder.ToString())
        }
        return $tokens.ToArray()
    }

    function Get-CommandLineRoot([string] $CommandLine) {
        $tokens = @(Split-WindowsCommandLine $CommandLine)
        for ($i = 0; $i -lt $tokens.Count; $i++) {
            $token = $tokens[$i]
            if ($token -ceq '--root' -and ($i + 1) -lt $tokens.Count) {
                return $tokens[$i + 1]
            }
            if ($token.StartsWith('--root=', [System.StringComparison]::Ordinal)) {
                return $token.Substring(7)
            }
        }
        return $null
    }

    # Match only Koru windows from this checkout whose explicit --root equals
    # this exact root; other roots, other worktrees and installed builds stay untouched.
    function Get-RootWindowPids([string] $Executable, [string] $TargetRoot) {
        $targetExe = Normalize-RootPath $Executable
        $targetRootNorm = Normalize-RootPath $TargetRoot
        if (-not $targetExe -or -not $targetRootNorm) { return @() }
        $matched = New-Object System.Collections.Generic.List[int]
        $entries = @(Get-CimInstance Win32_Process -Filter "Name='koru.exe'" -ErrorAction SilentlyContinue)
        foreach ($entry in $entries) {
            $candidateExe = Normalize-RootPath $entry.ExecutablePath
            if (-not $candidateExe -or -not [string]::Equals($candidateExe, $targetExe, [System.StringComparison]::OrdinalIgnoreCase)) {
                continue
            }
            $candidateRoot = Normalize-RootPath (Get-CommandLineRoot $entry.CommandLine)
            if ($candidateRoot -and [string]::Equals($candidateRoot, $targetRootNorm, [System.StringComparison]::OrdinalIgnoreCase)) {
                $matched.Add([int]$entry.ProcessId)
            }
        }
        return $matched.ToArray()
    }

    function Stop-RootWindows([string] $Executable, [string] $TargetRoot) {
        $windowPids = @(Get-RootWindowPids $Executable $TargetRoot)
        if ($windowPids.Count -eq 0) { return 0 }

        # Give each window its ordinary close path first while the root's Store
        # is still running so settings and pending snapshots can flush cleanly.
        foreach ($windowPid in $windowPids) {
            $proc = Get-Process -Id $windowPid -ErrorAction SilentlyContinue
            if ($proc -and -not $proc.HasExited) {
                [void] $proc.CloseMainWindow()
            }
        }

        $deadline = [DateTime]::UtcNow.AddMilliseconds(2500)
        while ([DateTime]::UtcNow -lt $deadline) {
            $alive = @($windowPids | Where-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue })
            if ($alive.Count -eq 0) { break }
            Start-Sleep -Milliseconds 100
        }

        $survivors = @($windowPids | Where-Object { Get-Process -Id $_ -ErrorAction SilentlyContinue })
        foreach ($windowPid in $survivors) {
            try {
                Stop-Process -Id $windowPid -Force -ErrorAction Stop
                Wait-Process -Id $windowPid -Timeout 5 -ErrorAction SilentlyContinue
            } catch {
                if (Get-Process -Id $windowPid -ErrorAction SilentlyContinue) {
                    throw "[Koru] could not stop Koru window pid ${windowPid} for ${TargetRoot}: $($_.Exception.Message)"
                }
            }
        }
        return $windowPids.Count
    }

    if ($Action -eq "Open") {
        if (-not (Test-Path -LiteralPath $agent) -or -not (Test-Path -LiteralPath $app) -or -not (Test-Path -LiteralPath $reader)) {
            throw "Koru is not built; run koru.bat root `"$Root`" first"
        }
        $status = Get-AgentStatus $agent $Root
        if ($status -match '(?m)^running, version ') {
            & $agent --root $Root open
            if ($LASTEXITCODE -ne 0) {
                throw "Koru Agent could not open the workspace window (exit $LASTEXITCODE)"
            }
            exit 0
        }
        # Start a root not yet running from these same built binaries.
    }

    if ($Action -eq "Stop") {
        $closed = Stop-RootWindows $app $Root
        Stop-RootServices
        if ($closed -gt 0) {
            Write-Host "[Koru] stopped $closed Koru window(s) and root services: $Root"
        } else {
            Write-Host "[Koru] stopped root services: $Root"
        }
        exit 0
    }

    # Two files, narrowest last, and the shell beats both.
    #
    # The repository one, `.env.production` - the same file `koru.bat run`
    # reads - names the Koru Cloud this root signs in to; it survives a reboot,
    # a fresh worktree and a new channel root. Whoever runs a Cloud writes
    # their own (CONTRIBUTING.md); anybody else has none. The root one, the
    # root's own `.env.local`, is for what genuinely differs between roots --
    # the LAN address a second machine or a phone must be told, rather than
    # the loopback a single machine uses.
    #
    # **No repository file is no Cloud, said in one line** -- koru.bat's rule.
    # The Cloud's own names are cleared after both files, so neither a stale
    # shell value nor a root's own file can quietly become the Cloud a root
    # with no desktop file talks to. With a file, everything applies unchanged.
    $desktopFile = ".env.production"
    $desktopPath = Join-Path $repo $desktopFile
    $cloudConfigured = Test-Path -LiteralPath $desktopPath
    if ($cloudConfigured) {
        Write-Host "[Koru] configuration: $desktopFile"
        Import-DotenvFile $desktopPath "desktop settings" | Out-Null
    }
    Import-DotenvFile (Join-Path $Root ".env.local") "root settings" | Out-Null

    if (-not $cloudConfigured) {
        foreach ($name in @("KORU_PUBLIC_API_ORIGIN", "KORU_PUBLIC_API_ISSUER", "KORU_PUBLIC_API_CREDENTIAL_ROLLOUT")) {
            [Environment]::SetEnvironmentVariable($name, $null, "Process")
        }
        Write-Host "[Koru] no ${desktopFile}: starting with Koru Cloud not configured; CONTRIBUTING.md says how to set one up."
    } elseif ([string]::IsNullOrWhiteSpace([Environment]::GetEnvironmentVariable("KORU_PUBLIC_API_ORIGIN", "Process"))) {
        # **No guessing an API here.** Answering a missing origin by pointing
        # this root at some default would be the wrong-API-for-an-afternoon
        # failure wearing a helpful face. With no origin at all this root has
        # no Cloud, which is a valid choice (an empty file says so), and the
        # Agent says the same when it starts.
        Write-Warning "Koru account sign-in is unavailable in this root: $desktopFile names no KORU_PUBLIC_API_ORIGIN."
    } else {
        Write-Host "[Koru] account client: $([Environment]::GetEnvironmentVariable('KORU_PUBLIC_API_ORIGIN', 'Process'))"
    }
    Use-SharedDevelopmentDictionaries $repo
    Write-Host "[Koru] isolated root: $Root"
    if ($Action -eq "Start") {
        Build-RootBinaries $repo @($app, $agent, $reader, $bridge)
        if ($RegisterMcp) {
            Write-Host "[Koru] registering $mcpName on isolated root: $Root"
            Register-McpBridge $mcpName $bridge $Root
        }
        # Reuse the Agent for this exact root as well as its on-disk binaries.
        $status = Get-AgentStatus $agent $Root
        if ($status -match '(?m)^running, version ') {
            & $agent --root $Root open
            if ($LASTEXITCODE -ne 0) {
                throw "Koru Agent could not open the workspace window (exit $LASTEXITCODE)"
            }
            exit 0
        }
    }

    # Start-Process joins ArgumentList into a Windows command line. Quote the
    # value explicitly so a root below a user folder with spaces stays one arg.
    # A trailing backslash escapes the closing quote under Windows' native
    # argv rules (`C:\` is the important case), so double trailing slashes.
    $escapedRoot = $Root -replace '(\\+)$', '$1$1'
    $rootArg = '"' + $escapedRoot.Replace('"', '\"') + '"'
    $agentProcess = Start-Process `
        -FilePath $agent `
        -ArgumentList @("--root", $rootArg, "--tray") `
        -WorkingDirectory $repo `
        -WindowStyle Hidden `
        -PassThru

    # **Both questions come out of one answer now.** `koru-agent status` prints
    # whether the Agent is running and, on its own line, whether a gateway is
    # serving on this root - the second probed directly against the gateway's
    # rendezvous rather than taken from what the Agent believes about its child,
    # so a wedged supervisor cannot report a stack that is not there. The
    # command it replaces, `koru-api-gateway --root <root> status`, went with
    # the executable.
    $agentReady = $false
    $gatewayReady = $false
    for ($attempt = 0; $attempt -lt 200; $attempt++) {
        Start-Sleep -Milliseconds 100
        $status = Get-AgentStatus $agent $Root
        $agentReady = $status -match '(?m)^running, version '
        $gatewayReady = $status -match '(?m)^\s*gateway:\s+serving'
        if ($agentReady -and $gatewayReady) {
            break
        }
        if ($agentProcess.HasExited) {
            break
        }
    }
    if (-not $agentReady) {
        throw "Koru Agent did not become ready for $Root"
    }
    if (-not $gatewayReady) {
        throw "Koru API Gateway did not become ready for $Root"
    }

    Write-Host "[Koru] API Gateway ready, Agent pid $($agentProcess.Id)"
    Write-Host "[Koru] rooted Agent global shortcuts are enabled; Windows arbitrates conflicts"
    Write-Host "[Koru] stop services with: koru.bat root-stop `"$Root`""
    Write-Host "[Koru] asking the Agent to launch Koru..."
    # The Agent spawns the window, with the Agent's own root. workspace.destroy
    # and workspace.migrate need the Agent's vouch, which it gives any process
    # running the koru.exe beside it (ADR-267).
    & $agent --root $Root open
    if ($LASTEXITCODE -ne 0) {
        throw "Koru Agent could not open the workspace window (exit $LASTEXITCODE)"
    }
} catch {
    Write-Error $_
    exit 1
} finally {
    Pop-Location
}
