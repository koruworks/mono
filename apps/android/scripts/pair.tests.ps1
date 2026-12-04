# SPDX-License-Identifier: MPL-2.0

# No Pester/SDK/phone/network dependency and no sleeping. Every adb call,
# question and pause is a scriptblock port recording what it was asked.
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'Pair.psm1') -Force
$script:passed = 0

function Assert-Equal($actual, $expected, [string] $because) {
    if ($actual -cne $expected) { throw "${because}: expected '$expected', received '$actual'" }
}
function Assert-True([bool] $value, [string] $because) {
    if (-not $value) { throw $because }
}
function Test-Case([string] $name, [scriptblock] $body) {
    & $body
    $script:passed += 1
    Write-Host "PASS $name"
}

$Phone = 'adb-HA1HAMMT-zBoAgN._adb-tls-connect._tcp device product:tokay model:Pixel_9 device:tokay'
$PairOffer = "adb-HA1HAMMT-zBoAgN`t_adb-tls-pairing._tcp`t192.168.1.20:37215"
$ConnectOffer = "adb-HA1HAMMT-zBoAgN`t_adb-tls-connect._tcp`t192.168.1.20:41437"
$Paired = 'Successfully paired to 192.168.1.20:37215 [guid=adb-HA1HAMMT-zBoAgN]'

function New-Rig {
    $state = @{
        Calls = [System.Collections.Generic.List[string]]::new()
        Reports = [System.Collections.Generic.List[string]]::new()
        Questions = [System.Collections.Generic.List[string]]::new()
        Waits = 0
        # One listing per `adb devices -l`; the last one repeats.
        Listings = @(, @('List of devices attached'))
        ListingExit = 0
        Listed = 0
        # One answer per `adb mdns services`; the last one repeats.
        Services = @(, @('List of discovered mdns services'))
        Searched = 0
        PairLines = @($Paired)
        ConnectLines = @('connected to 192.168.1.20:41437')
        # A device that appears only once `adb connect` has been run.
        AfterConnect = $null
        Answers = [System.Collections.Generic.Queue[string]]::new()
    }
    $state.Adb = {
        param([string[]] $Arguments)
        $state.Calls.Add($Arguments -join ' ')
        switch ($Arguments[0]) {
            'devices' {
                $index = [Math]::Min($state.Listed, $state.Listings.Count - 1)
                $state.Listed += 1
                return [pscustomobject]@{ ExitCode = $state.ListingExit; Lines = $state.Listings[$index] }
            }
            'mdns' {
                $index = [Math]::Min($state.Searched, $state.Services.Count - 1)
                $state.Searched += 1
                return [pscustomobject]@{ ExitCode = 0; Lines = $state.Services[$index] }
            }
            'pair' { return [pscustomobject]@{ ExitCode = 0; Lines = $state.PairLines } }
            'connect' {
                if ($null -ne $state.AfterConnect) { $state.Listings = @(, $state.AfterConnect) }
                return [pscustomobject]@{ ExitCode = 0; Lines = $state.ConnectLines }
            }
            default { throw "Unexpected fake adb operation: $($Arguments[0])" }
        }
    }.GetNewClosure()
    $state.Ask = {
        param($prompt)
        $state.Questions.Add($prompt)
        if ($state.Answers.Count -eq 0) { throw "Nothing left to answer: $prompt" }
        return $state.Answers.Dequeue()
    }.GetNewClosure()
    $state.Report = { param($message) $state.Reports.Add($message) }.GetNewClosure()
    $state.Wait = { param($milliseconds) $state.Waits += 1 }.GetNewClosure()
    return $state
}

function Invoke-Rig($rig, [string] $address = '', [string] $code = '', [bool] $canAsk = $true, [int] $attempts = 3) {
    Invoke-KoruPair -Address $address -Code $code -CanAsk $canAsk -Attempts $attempts `
        -Adb $rig.Adb -Ask $rig.Ask -Report $rig.Report -Wait $rig.Wait
}

Test-Case 'arguments pair, then the advertised connect port is used, not the pairing port' {
    $rig = New-Rig
    $rig.Services = @(, @('List of discovered mdns services', $ConnectOffer))
    $rig.AfterConnect = @('List of devices attached', $Phone)
    $result = Invoke-Rig $rig '192.168.1.20:37215' '123456'
    Assert-Equal $result.ExitCode 0 'exit'
    Assert-Equal $result.Code 'pair_complete' 'code'
    Assert-Equal $result.Model 'Pixel_9' 'model'
    Assert-Equal ($rig.Calls -join ' | ') 'devices -l | pair 192.168.1.20:37215 123456 | devices -l | mdns services | connect 192.168.1.20:41437 | devices -l' 'adb calls'
    Assert-Equal $rig.Questions.Count 0 'nothing was asked'
    Assert-True (-not (($rig.Reports -join "`n").Contains('123456'))) 'the code was reported back'
}

Test-Case 'a phone adb connects by itself needs no connect call and no wait' {
    $rig = New-Rig
    $rig.Listings = @(@('List of devices attached'), @('List of devices attached', $Phone))
    $result = Invoke-Rig $rig '192.168.1.20:37215' '123456'
    Assert-Equal $result.ExitCode 0 'exit'
    Assert-True (-not (($rig.Calls -join ' | ').Contains('connect '))) 'connect was called'
    Assert-Equal $rig.Waits 0 'waits'
}

Test-Case 'with no arguments a phone offering a code is found, and only the code is asked' {
    $rig = New-Rig
    $rig.Services = @(, @('List of discovered mdns services', $PairOffer, $ConnectOffer))
    $rig.AfterConnect = @('List of devices attached', $Phone)
    $rig.Answers.Enqueue('123 456')
    $result = Invoke-Rig $rig
    Assert-Equal $result.ExitCode 0 'exit'
    Assert-Equal $rig.Questions.Count 1 'questions'
    Assert-True ($rig.Calls -ccontains 'pair 192.168.1.20:37215 123456') 'the found address and the typed code were not paired'
    Assert-True (($rig.Reports -join "`n").Contains('Wireless debugging > Pair device with pairing code')) 'where to look was not said'
}

Test-Case 'with nothing found the address is asked, a wrong one is asked again, and Enter looks again' {
    $rig = New-Rig
    $rig.AfterConnect = @('List of devices attached', $Phone)
    $rig.Services = @(
        @('List of discovered mdns services'),
        @('List of discovered mdns services'),
        @('List of discovered mdns services'),
        @('List of discovered mdns services', $ConnectOffer)
    )
    foreach ($answer in @('', 'not-an-address', '192.168.1.20:37215', '000042')) { $rig.Answers.Enqueue($answer) }
    $result = Invoke-Rig $rig
    Assert-Equal $result.ExitCode 0 'exit'
    Assert-True ($rig.Calls -ccontains 'pair 192.168.1.20:37215 000042') 'a code with leading zeros was not kept whole'
    Assert-True (($rig.Reports -join "`n").Contains('that is not an IP:port')) 'the wrong address was not explained'
}

Test-Case 'several phones offering a code are listed and one is chosen by number' {
    $rig = New-Rig
    $rig.Services = @(, @($PairOffer, "adb-OTHER-abcdef`t_adb-tls-pairing._tcp`t192.168.1.31:40001"))
    $rig.Listings = @(@('List of devices attached'), @('List of devices attached', 'adb-OTHER-abcdef._adb-tls-connect._tcp device model:Tab_S9'))
    foreach ($answer in @('2', '654321')) { $rig.Answers.Enqueue($answer) }
    $rig.PairLines = @('Successfully paired to 192.168.1.31:40001 [guid=adb-OTHER-abcdef]')
    $result = Invoke-Rig $rig
    Assert-Equal $result.ExitCode 0 'exit'
    Assert-True ($rig.Calls -ccontains 'pair 192.168.1.31:40001 654321') 'the second phone was not the one paired'
}

Test-Case 'a refused pairing says so in adb''s words and connects nothing' {
    $rig = New-Rig
    $rig.PairLines = @('Failed: Wrong password or connection was dropped.')
    $result = Invoke-Rig $rig '192.168.1.20:37215' '123456'
    Assert-Equal $result.ExitCode 1 'exit'
    Assert-Equal $result.Code 'pair_refused' 'code'
    Assert-True (($rig.Reports -join "`n").Contains('adb: Failed: Wrong password')) 'adb''s reason was dropped'
    Assert-Equal ($rig.Calls -join ' | ') 'devices -l | pair 192.168.1.20:37215 123456' 'adb calls'
}

Test-Case 'a bad address or code is refused before adb is asked to pair' {
    foreach ($case in @(
            @('192.168.1.20', '123456', 'pair_address_invalid'),
            @('-s:5555', '123456', 'pair_address_invalid'),
            @('192.168.1.20:99999', '123456', 'pair_address_invalid'),
            @('192.168.1.20:37215', '12345', 'pair_code_invalid'),
            @('192.168.1.20:37215', 'abcdef', 'pair_code_invalid'))) {
        $rig = New-Rig
        $result = Invoke-Rig $rig $case[0] $case[1]
        Assert-Equal $result.ExitCode 2 "exit for $($case[0]) $($case[1])"
        Assert-Equal $result.Code $case[2] "code for $($case[0]) $($case[1])"
        Assert-True (-not (($rig.Calls -join ' | ').Contains('pair '))) 'adb pair ran on a bad value'
    }
}

Test-Case 'with prompts off, a missing address or code is a usage error and nothing is asked' {
    $rig = New-Rig
    $result = Invoke-Rig $rig '' '' $false
    Assert-Equal $result.ExitCode 2 'exit without an address'
    Assert-Equal $result.Code 'pair_address_required' 'code without an address'
    $rig = New-Rig
    $result = Invoke-Rig $rig '192.168.1.20:37215' '' $false
    Assert-Equal $result.Code 'pair_code_required' 'code without a code'
    Assert-Equal $rig.Questions.Count 0 'questions'
}

Test-Case 'paired but never connected asks for the connect address, then says what is left to do' {
    $rig = New-Rig
    foreach ($answer in @('192.168.1.20:37215:x', '')) { $rig.Answers.Enqueue($answer) }
    $result = Invoke-Rig $rig '192.168.1.20:37215' '123456'
    Assert-Equal $result.ExitCode 1 'exit'
    Assert-Equal $result.Code 'pair_not_connected' 'code'
    Assert-True $result.Paired 'pairing was not recorded'
    Assert-Equal $rig.Waits 3 'one wait per look'
    Assert-True (($rig.Reports -join "`n").Contains('It is not the pairing port')) 'the two ports were not told apart'
}

Test-Case 'the connect address typed by hand connects the phone' {
    $rig = New-Rig
    $rig.AfterConnect = @('List of devices attached', '192.168.1.20:41437 device product:tokay model:Pixel_9 device:tokay')
    $rig.Answers.Enqueue('192.168.1.20:41437')
    $result = Invoke-Rig $rig '192.168.1.20:37215' '123456'
    Assert-Equal $result.ExitCode 0 'exit'
    Assert-Equal $result.Serial '192.168.1.20:41437' 'serial'
    Assert-True ($rig.Calls -ccontains 'connect 192.168.1.20:41437') 'the typed address was not connected'
}

Test-Case 'pairing again a phone that is already connected still ends connected' {
    $rig = New-Rig
    $rig.Listings = @(, @('List of devices attached', $Phone, 'emulator-5554 device model:sdk_gphone64'))
    $result = Invoke-Rig $rig '192.168.1.20:37215' '123456'
    Assert-Equal $result.ExitCode 0 'exit'
    Assert-Equal $result.Model 'Pixel_9' 'the emulator was mistaken for the phone'
}

Test-Case 'cancelling at the code pairs nothing' {
    $rig = New-Rig
    $rig.Answers.Enqueue('')
    $result = Invoke-Rig $rig '192.168.1.20:37215'
    Assert-Equal $result.ExitCode 1 'exit'
    Assert-Equal $result.Code 'pair_cancelled' 'code'
    Assert-Equal ($rig.Calls -join ' | ') 'devices -l' 'adb calls'
}

Test-Case 'the services listing is read by its service column, whatever the name holds' {
    $services = @(Get-KoruMdnsServices -Lines @(
            'List of discovered mdns services',
            "adb-HA1HAMMT-zBoAgN (2)`t_adb-tls-connect._tcp`t192.168.1.20:41437",
            "adb-HA1HAMMT-zBoAgN (2)`t_adb-tls-pairing._tcp`t192.168.1.20:37215",
            "printer`t_ipp._tcp`t192.168.1.9:631",
            "bad`t_adb-tls-connect._tcp`t-oops:1",
            ''))
    Assert-Equal $services.Count 2 'services'
    Assert-Equal $services[0].Name 'adb-HA1HAMMT-zBoAgN (2)' 'a name with a space'
    Assert-Equal $services[1].Kind 'pairing' 'kind'
    Assert-True (Test-KoruPairAddress '[fe80::1%wlan0]:37215') 'a bracketed IPv6 address was refused'
    Assert-True (Test-KoruPairAddress 'pixel.local:37215') 'a host name was refused'
}

Write-Host "$script:passed pair checks passed."
