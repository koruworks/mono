# SPDX-License-Identifier: MPL-2.0

# Exercise startup decisions with process/filesystem/Cargo doubles. The launcher
# itself is never run, and no Koru process or data root is inspected or changed.
$ErrorActionPreference = "Stop"
$errors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile(
    (Join-Path $PSScriptRoot "root-stack.ps1"), [ref] $null, [ref] $errors)
if ($errors.Count) { throw ($errors | Out-String) }
foreach ($name in @("Test-RootBinariesInUse", "Build-RootBinaries")) {
    $definition = $ast.FindAll({ param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst]
    }, $false) | Where-Object { $_.Name -eq $name }
    if (@($definition).Count -ne 1) { throw "Missing helper $name" }
    . ([scriptblock]::Create($definition.Extent.Text))
}
$script:processFixtures = @()
$script:missing = @()
$script:builds = 0
$script:cargoExit = 0
function Get-Process { param($Name, $ErrorAction)
    @($script:processFixtures | Where-Object { $_.Name -eq $Name })
}
function Test-Path { param($LiteralPath) $LiteralPath -notin $script:missing }
function cargo {
    $script:builds++
    $global:LASTEXITCODE = $script:cargoExit
}
function Stop-Process { throw "Startup must never stop a process" }
function Check([string] $Name, [bool] $Passed) {
    if (-not $Passed) { throw "FAIL $Name" }
}
$repo = 'D:\fixture'
$images = @('D:\fixture\target\debug\koru.exe',
    'D:\fixture\target\debug\koru-agent.exe',
    'D:\fixture\target\debug\koru-read-worker.exe')
# Each sibling can hold an executable lock even without an open window.
foreach ($image in $images) {
    $script:processFixtures = @([pscustomobject]@{
        Name = [IO.Path]::GetFileNameWithoutExtension($image); Path = $image.ToUpperInvariant()
    })
    Build-RootBinaries $repo $images
    Check "running sibling reuses binaries" ($script:builds -eq 0)
}
$script:processFixtures = @([pscustomobject]@{ Name = 'koru'; Path = 'D:\other\koru.exe' })
Build-RootBinaries $repo $images
Check "other checkout does not block this build" ($script:builds -eq 1)
$script:processFixtures = @([pscustomobject]@{ Name = 'koru'; Path = $null })
Build-RootBinaries $repo $images
Check "unknown image path is not replaced" ($script:builds -eq 1)
$script:missing = @($images[2])
$failed = $false
try { Build-RootBinaries $repo $images } catch { $failed = $_.ToString().Contains('required binary is missing') }
Check "incomplete running installation explains refusal" $failed
Check "incomplete running installation does not build" ($script:builds -eq 1)
$script:missing = @()
$script:processFixtures = @()
Build-RootBinaries $repo $images
Check "idle checkout builds" ($script:builds -eq 2)
$script:cargoExit = 101
$failed = $false
try { Build-RootBinaries $repo $images } catch { $failed = $_.ToString().Contains('No process was stopped') }
Check "failed build does not try to stop processes" $failed
Check "launcher has no forced-stop helper" (-not $ast.Extent.Text.Contains('stop-exact-exe.ps1'))
Write-Host 'PASS root startup preserves running binaries and only builds when idle'
