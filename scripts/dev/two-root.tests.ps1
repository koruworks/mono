# SPDX-License-Identifier: MPL-2.0

# Tests for two-root.ps1's pure helpers: root normalization, exact and
# overlapping root comparison, and reading --root out of a Windows command
# line.
#
# **The script itself is never run.** Its file is parsed and only the helper
# function definitions named below are lifted out of the syntax tree and
# defined here, so no top-level statement of two-root.ps1 executes and nothing
# here starts, inspects or stops a process.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\dev\two-root.tests.ps1
#
# Exits 0 when every check passes and 1 otherwise.

$ErrorActionPreference = "Stop"
$helpers = @(
    "ConvertTo-NormalRoot", "Test-SameRoot", "Test-RootOverlap",
    "Split-WindowsCommandLine", "Get-RootArgument", "Test-CommandLineHasRoot",
    "ConvertTo-QuotedArgument"
)
$parseErrors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile(
    (Join-Path $PSScriptRoot "two-root.ps1"), [ref] $null, [ref] $parseErrors)
if ($parseErrors.Count -gt 0) {
    $parseErrors | ForEach-Object { Write-Host "PARSE $($_.Extent.StartLineNumber): $($_.Message)" }
    exit 1
}
$definitions = $ast.FindAll({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst]
}, $false)
foreach ($name in $helpers) {
    $definition = @($definitions | Where-Object { $_.Name -eq $name })
    if ($definition.Count -ne 1) {
        Write-Host "MISSING helper $name in two-root.ps1"
        exit 1
    }
    # Defined at script scope: `function` inside a dot-sourced script block
    # lands in the caller's scope.
    . ([scriptblock]::Create($definition[0].Extent.Text))
}
$ErrorActionPreference = "Continue"

$script:failures = 0
$script:checks = 0

function Check([string] $Name, $Actual, $Expected) {
    $script:checks++
    if ($Actual -is [array] -or $Expected -is [array]) {
        $same = (@($Actual) -join "`n") -ceq (@($Expected) -join "`n") -and @($Actual).Count -eq @($Expected).Count
    } else {
        $same = $Actual -ceq $Expected
    }
    if (-not $same) {
        $script:failures++
        Write-Host "FAIL $Name"
        Write-Host "     expected: $(@($Expected) -join ' | ')"
        Write-Host "     actual:   $(@($Actual) -join ' | ')"
    }
}

# --- normalization --------------------------------------------------------
Check "absolute path is kept" (ConvertTo-NormalRoot 'D:\work\root-a' $null) 'D:\work\root-a'
Check "trailing separator is dropped" (ConvertTo-NormalRoot 'D:\work\root-a\' $null) 'D:\work\root-a'
Check "forward slashes become backslashes" (ConvertTo-NormalRoot 'D:/work/root-a/' $null) 'D:\work\root-a'
Check "dot segments are resolved" (ConvertTo-NormalRoot 'D:\work\x\..\root-a\.' $null) 'D:\work\root-a'
Check "verbatim prefix is dropped" (ConvertTo-NormalRoot '\\?\D:\work\root-a' $null) 'D:\work\root-a'
Check "verbatim UNC becomes UNC" (ConvertTo-NormalRoot '\\?\UNC\server\share\root' $null) '\\server\share\root'
Check "relative path resolves against the base" (ConvertTo-NormalRoot 'target\two-root\root-a' 'D:\repo') 'D:\repo\target\two-root\root-a'
Check "relative path with no base is unusable" (ConvertTo-NormalRoot 'target\root-a' $null) $null
Check "drive-relative path with no base is unusable" (ConvertTo-NormalRoot 'D:root-a' $null) $null
Check "current-drive path with no base is unusable" (ConvertTo-NormalRoot '\work\root-a' $null) $null
Check "empty path is unusable" (ConvertTo-NormalRoot '' $null) $null
Check "drive root keeps its separator" (ConvertTo-NormalRoot 'D:\' $null) 'D:\'

# --- exact comparison -----------------------------------------------------
Check "same root, different case" (Test-SameRoot 'D:\Work\Root-A' 'd:\work\root-a') $true
Check "same root, trailing separator" (Test-SameRoot 'D:\work\root-a\' 'D:\work\root-a') $true
Check "different roots" (Test-SameRoot 'D:\work\root-a' 'D:\work\root-b') $false
Check "prefix is not the same root" (Test-SameRoot 'D:\work\root-a' 'D:\work\root-ab') $false
Check "child is not the same root" (Test-SameRoot 'D:\work\root-a' 'D:\work\root-a\store') $false
Check "no root equals nothing" (Test-SameRoot $null 'D:\work\root-a') $false
Check "relative root equals nothing" (Test-SameRoot 'root-a' 'D:\work\root-a') $false

# --- overlap --------------------------------------------------------------
Check "siblings root-a and root-b do not overlap" (Test-RootOverlap 'D:\t\root-a' 'D:\t\root-b') $false
Check "root-a and root-ab overlap" (Test-RootOverlap 'D:\t\root-a' 'D:\t\root-ab') $true
Check "root-ab and root-a overlap" (Test-RootOverlap 'D:\t\root-ab' 'D:\t\root-a') $true
Check "nested root overlaps" (Test-RootOverlap 'D:\t\root-a' 'D:\t\root-a\inner') $true
Check "overlap ignores case" (Test-RootOverlap 'D:\T\ROOT-A' 'd:\t\root-a\inner') $true
Check "equal roots are not an overlap" (Test-RootOverlap 'D:\t\root-a' 'd:\t\root-a\') $false
Check "temp test root does not overlap" (Test-RootOverlap 'D:\repo\target\two-root\root-a' 'C:\Users\me\AppData\Local\Temp\.tmpX1') $false

# --- command-line splitting -----------------------------------------------
Check "plain arguments" (Split-WindowsCommandLine 'koru.exe --root D:\t\root-a') @('koru.exe', '--root', 'D:\t\root-a')
Check "quoted program and value with a space" (Split-WindowsCommandLine '"C:\Program Files\Koru\koru.exe" --root "D:\my roots\root-a"') @('C:\Program Files\Koru\koru.exe', '--root', 'D:\my roots\root-a')
Check "quoted value ending in an escaped backslash" (Split-WindowsCommandLine 'koru.exe --root "D:\my roots\\"') @('koru.exe', '--root', 'D:\my roots\')
Check "backslashes before a non-quote are literal" (Split-WindowsCommandLine 'a.exe \\server\share\x') @('a.exe', '\\server\share\x')
Check "escaped quote is literal" (Split-WindowsCommandLine 'a.exe "say \"hi\""') @('a.exe', 'say "hi"')
Check "doubled quote inside quotes is literal" (Split-WindowsCommandLine 'a.exe "a""b"') @('a.exe', 'a"b')
Check "tabs and runs of spaces separate" (Split-WindowsCommandLine "a.exe   x`t y") @('a.exe', 'x', 'y')
Check "quotes join parts of one argument" (Split-WindowsCommandLine 'a.exe --root="D:\my roots\root-a"') @('a.exe', '--root=D:\my roots\root-a')
Check "one backslash before a quote makes a literal quote" (Split-WindowsCommandLine 'a.exe "D:\x\" y') @('a.exe', 'D:\x" y')
Check "program name keeps its backslashes" (Split-WindowsCommandLine 'D:\t\debug\koru.exe') @('D:\t\debug\koru.exe')
$emptySplit = Split-WindowsCommandLine ''
Check "empty command line" $emptySplit.Count 0

# --- reading --root -------------------------------------------------------
Check "root from separate value" (Get-RootArgument @('koru.exe', '--store-profile', 'x', '--root', 'D:\t\root-a')) 'D:\t\root-a'
Check "root from equals form" (Get-RootArgument @('koru.exe', '--root=D:\t\root-a')) 'D:\t\root-a'
Check "first root wins" (Get-RootArgument @('koru.exe', '--root', 'D:\t\root-a', '--root', 'D:\t\root-b')) 'D:\t\root-a'
Check "no root" (Get-RootArgument @('koru.exe', '--store-profile', 'x')) $null
Check "root with no value" (Get-RootArgument @('koru.exe', '--root')) $null
Check "empty equals value" (Get-RootArgument @('koru.exe', '--root=')) $null
Check "program name is never the flag" (Get-RootArgument @('--root', 'D:\t\root-a')) $null
Check "a longer flag is not --root" (Get-RootArgument @('koru.exe', '--rootless', 'D:\t\root-a')) $null

# --- the selection Stop uses ----------------------------------------------
$rootA = 'D:\repo\target\two-root\root-a'
Check "window spawned by the Agent is selected" (Test-CommandLineHasRoot 'D:\repo\target\debug\koru.exe --store-profile 30259104-220c-4d97-9921-6deb94ee3b12 --root D:\repo\target\two-root\root-a' $rootA) $true
Check "quoted, differently cased root is selected" (Test-CommandLineHasRoot '"D:\repo\target\debug\koru.exe" "--root" "d:\REPO\target\two-root\root-a\\"' $rootA) $true
Check "a mangled quoted root is not selected and does not throw" (Test-CommandLineHasRoot 'koru.exe --root "D:\repo\target\two-root\root-a\"' $rootA) $false
Check "owner's unrooted window is never selected" (Test-CommandLineHasRoot '"C:\Users\me\AppData\Local\Programs\Koru\koru.exe"' $rootA) $false
Check "owner's unrooted window with other flags is never selected" (Test-CommandLineHasRoot 'koru.exe --store-profile 30259104-220c-4d97-9921-6deb94ee3b12' $rootA) $false
Check "the other root's window is not selected" (Test-CommandLineHasRoot 'koru.exe --root D:\repo\target\two-root\root-b' $rootA) $false
Check "a prefix-sharing root is not selected" (Test-CommandLineHasRoot 'koru.exe --root D:\repo\target\two-root\root-ab' $rootA) $false
Check "a nested root is not selected" (Test-CommandLineHasRoot 'koru.exe --root D:\repo\target\two-root\root-a\x' $rootA) $false
Check "the root merely mentioned elsewhere is not selected" (Test-CommandLineHasRoot 'koru.exe --profile D:\repo\target\two-root\root-a' $rootA) $false
Check "a withheld command line is not selected" (Test-CommandLineHasRoot $null $rootA) $false
Check "a relative root is not selected" (Test-CommandLineHasRoot 'koru.exe --root target\two-root\root-a' $rootA) $false

# --- quoting for Start-Process --------------------------------------------
Check "plain root is quoted" (ConvertTo-QuotedArgument 'D:\t\root-a') '"D:\t\root-a"'
Check "trailing backslash is doubled" (ConvertTo-QuotedArgument 'C:\') '"C:\\"'
Check "quoting round-trips through the splitter" (Get-RootArgument (Split-WindowsCommandLine ('koru-agent.exe --root ' + (ConvertTo-QuotedArgument 'D:\my roots\root-a')))) 'D:\my roots\root-a'

Write-Host "$($script:checks) checks, $($script:failures) failed"
if ($script:failures -gt 0) { exit 1 }
exit 0
