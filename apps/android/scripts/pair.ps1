# SPDX-License-Identifier: MPL-2.0

# Production boundary for `koru.bat pair`: the tests import the module with
# fake ports and never execute this file, adb, or a prompt.
#
# The address and code arrive in the environment rather than as arguments, as
# clean-install's target does: nothing a person typed is interpolated into a
# PowerShell command line.
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'Pair.psm1') -Force
$adbPath = $env:ADB
if ([string]::IsNullOrEmpty($adbPath)) {
    [Console]::Error.WriteLine('[koru] Run this through koru.bat pair, which finds adb first.')
    exit 1
}
$adb = {
    param([string[]] $Arguments)
    $ErrorActionPreference = 'Continue'
    $lines = @(& $adbPath @Arguments 2>&1 | ForEach-Object { "$_" })
    $code = $LASTEXITCODE
    [pscustomobject]@{ ExitCode = $code; Lines = $lines }
}.GetNewClosure()
$result = Invoke-KoruPair -Address ([string]$env:KORU_PAIR_ADDRESS) -Code ([string]$env:KORU_PAIR_CODE) `
    -CanAsk ([string]::IsNullOrEmpty($env:KORU_NO_PROMPT)) -Adb $adb `
    -Ask { param($prompt) Read-Host $prompt } `
    -Report { param($message) Write-Host $message } `
    -Wait { param($milliseconds) Start-Sleep -Milliseconds $milliseconds }
exit $result.ExitCode
