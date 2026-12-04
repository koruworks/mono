# SPDX-License-Identifier: MPL-2.0

# `koru.bat pair`: pair a phone with this computer over Wi-Fi (Android's
# wireless debugging), then connect to it, so the other launcher commands have
# a device without a cable.
#
# Two steps are one command here because they fail separately and adb reports
# them separately. `adb pair` trusts the phone and connects nothing; the phone
# then advertises a *different* port to connect to, and that port changes every
# time wireless debugging is switched on. A person who has just typed a code
# and sees "Successfully paired" reasonably expects a device, and gets none.
#
# Every adb call, question and pause is a port, so the tests run the whole
# flow with no SDK, phone, network or sleep.

Set-StrictMode -Version Latest

# Ready devices only: `unauthorized` and `offline` lines are not something a
# launcher command can use, so they do not count as connected.
function Get-KoruReadyDevices {
    param([string[]] $Lines)
    foreach ($line in $Lines) {
        if ($line -notmatch '^(?<serial>.+?)\s+device(?:\s+(?<detail>.*))?$') { continue }
        $serial = $Matches.serial.TrimEnd()
        $detail = if ($Matches.ContainsKey('detail')) { $Matches.detail } else { '' }
        $model = $serial
        if ($detail -match '(?:^|\s)model:(\S+)') { $model = $Matches[1] }
        [pscustomobject]@{ Serial = $serial; Model = $model }
    }
}

# `adb mdns services` prints one service per line, tab-separated:
#   adb-SERIAL-suffix   _adb-tls-pairing._tcp   192.168.1.20:37215
# A phone offers `pairing` only while its pairing dialog is open, and `connect`
# for as long as wireless debugging is on.
function Get-KoruMdnsServices {
    param([string[]] $Lines)
    foreach ($line in $Lines) {
        if ($line -notmatch '^(?<name>.+?)\s+_adb-tls-(?<kind>pairing|connect)\._tcp\.?\s+(?<address>\S+)\s*$') { continue }
        # Taken out before the address is checked: that check matches again.
        $service = [pscustomobject]@{ Name = $Matches.name.Trim(); Kind = $Matches.kind; Address = $Matches.address }
        if (Test-KoruPairAddress $service.Address) { $service }
    }
}

# HOST:PORT, where the host is an IPv4 address, a name, or a bracketed IPv6
# address. It must start with a letter, a digit or "[": a value starting with
# "-" would be read by adb as an option rather than as the address.
function Test-KoruPairAddress {
    param([AllowEmptyString()][string] $Address)
    if ($Address -notmatch '^(?<host>\[[0-9A-Fa-f:.]+(?:%[A-Za-z0-9._-]+)?\]|[A-Za-z0-9][A-Za-z0-9.-]*):(?<port>\d{1,5})$') { return $false }
    $port = [int]$Matches.port
    return ($port -ge 1 -and $port -le 65535)
}

function Get-KoruPairHost {
    param([string] $Address)
    return $Address.Substring(0, $Address.LastIndexOf(':'))
}

function Invoke-KoruPair {
    [CmdletBinding()]
    param(
        [AllowEmptyString()][string] $Address,
        [AllowEmptyString()][string] $Code,
        [bool] $CanAsk = $true,
        # How many one-second looks to give the phone to appear after pairing.
        [int] $Attempts = 10,
        [Parameter(Mandatory)][scriptblock] $Adb,
        [Parameter(Mandatory)][scriptblock] $Ask,
        [Parameter(Mandatory)][scriptblock] $Report,
        [Parameter(Mandatory)][scriptblock] $Wait
    )
    $paired = $false
    $pairAddress = $null
    try {
        $listing = & $Adb -Arguments @('devices', '-l')
        if ($listing.ExitCode -ne 0) { throw 'pair_device_listing_failed' }
        $before = @(Get-KoruReadyDevices -Lines $listing.Lines | ForEach-Object { $_.Serial })

        # 1. Which phone: the address its pairing dialog shows.
        if (-not [string]::IsNullOrWhiteSpace($Address)) {
            $pairAddress = $Address.Trim()
            if (-not (Test-KoruPairAddress $pairAddress)) { throw 'pair_address_invalid' }
        } else {
            if (-not $CanAsk) { throw 'pair_address_required' }
            & $Report '[koru] Pair a phone over Wi-Fi. The phone and this computer must be on the same network.'
            & $Report '[koru] On the phone: Settings > Developer options > Wireless debugging > Pair device with pairing code.'
            & $Report '[koru] (No Developer options? Settings > About phone, then tap Build number seven times.)'
            & $Report '[koru] Leave that dialog open. It shows a six-digit code and an IP address & port.'
            while ($null -eq $pairAddress) {
                $found = & $Adb -Arguments @('mdns', 'services')
                $offers = @()
                if ($found.ExitCode -eq 0) {
                    $offers = @(Get-KoruMdnsServices -Lines $found.Lines | Where-Object { $_.Kind -ceq 'pairing' })
                }
                if ($offers.Count -eq 1) {
                    $pairAddress = $offers[0].Address
                    & $Report "[koru] Found a phone offering a pairing code at $pairAddress."
                    break
                }
                if ($offers.Count -gt 1) {
                    & $Report '[koru] More than one phone is offering a pairing code:'
                    for ($index = 0; $index -lt $offers.Count; $index++) {
                        & $Report ("  {0}. {1}  {2}" -f ($index + 1), $offers[$index].Address, $offers[$index].Name)
                    }
                    $answer = ([string](& $Ask '   which one (number, or the IP:port from the dialog; blank to cancel)')).Trim()
                } else {
                    & $Report '[koru] No phone is offering a pairing code on this network yet.'
                    $answer = ([string](& $Ask '   IP address & port from the dialog (Enter to look again, q to cancel)')).Trim()
                    if ($answer -eq '') { continue }
                }
                if ($answer -eq '' -or $answer -ieq 'q') { throw 'pair_cancelled' }
                $number = 0
                if ($offers.Count -gt 1 -and [int]::TryParse($answer, [ref]$number) -and $number -ge 1 -and $number -le $offers.Count) {
                    $pairAddress = $offers[$number - 1].Address
                } elseif (Test-KoruPairAddress $answer) {
                    $pairAddress = $answer
                } else {
                    & $Report '   koru: that is not an IP:port, for example 192.168.1.20:37215.'
                }
            }
        }

        # 2. The code. Never reported back: it is on the phone's screen, and a
        # launcher log is not a place for it.
        $pairCode = ''
        if (-not [string]::IsNullOrWhiteSpace($Code)) {
            $pairCode = $Code -replace '\s', ''
            if ($pairCode -notmatch '^\d{6}$') { throw 'pair_code_invalid' }
        } else {
            if (-not $CanAsk) { throw 'pair_code_required' }
            while ($pairCode -eq '') {
                $answer = ([string](& $Ask '   six-digit pairing code (blank to cancel)')) -replace '\s', ''
                if ($answer -eq '') { throw 'pair_cancelled' }
                if ($answer -match '^\d{6}$') { $pairCode = $answer } else { & $Report '   koru: the code is six digits.' }
            }
        }

        # 3. Pair. adb's exit status is not what says it worked; its sentence is.
        $pairing = & $Adb -Arguments @('pair', $pairAddress, $pairCode)
        $pairLines = @($pairing.Lines | ForEach-Object { "$_".Trim() } | Where-Object { $_ })
        $success = @($pairLines | Where-Object { $_ -match '^Successfully paired' })
        if ($success.Count -eq 0) {
            foreach ($line in $pairLines) { & $Report "[koru] adb: $line" }
            throw 'pair_refused'
        }
        $paired = $true
        $guid = $null
        if ($success[0] -match '\[guid=(?<guid>[^\]]+)\]') { $guid = $Matches.guid }
        & $Report "[koru] Paired with the phone at $pairAddress. Connecting..."

        # 4. Connect. A paired phone advertises its own connect port, which is
        # never the pairing port. adb usually takes it up by itself; when it
        # does not, the advertised address is tried once, and then asked for.
        $pairHost = Get-KoruPairHost $pairAddress
        $tried = @()
        $device = $null
        $isPhone = {
            param($candidate)
            ($before -cnotcontains $candidate.Serial) -or
                ($null -ne $guid -and $candidate.Serial.StartsWith($guid)) -or
                $candidate.Serial.StartsWith("${pairHost}:")
        }
        for ($attempt = 1; $attempt -le $Attempts -and $null -eq $device; $attempt++) {
            $listing = & $Adb -Arguments @('devices', '-l')
            if ($listing.ExitCode -eq 0) {
                $device = Get-KoruReadyDevices -Lines $listing.Lines | Where-Object { & $isPhone $_ } | Select-Object -First 1
            }
            if ($null -ne $device) { break }
            $found = & $Adb -Arguments @('mdns', 'services')
            if ($found.ExitCode -eq 0) {
                $advertised = Get-KoruMdnsServices -Lines $found.Lines | Where-Object {
                    $_.Kind -ceq 'connect' -and ($tried -cnotcontains $_.Address) -and
                    (($null -ne $guid -and $_.Name -ceq $guid) -or (Get-KoruPairHost $_.Address) -ceq $pairHost)
                } | Select-Object -First 1
                if ($null -ne $advertised) {
                    $tried += $advertised.Address
                    $null = & $Adb -Arguments @('connect', $advertised.Address)
                    continue
                }
            }
            & $Wait 1000
        }
        while ($null -eq $device -and $CanAsk) {
            & $Report '[koru] The phone is paired but has not connected by itself.'
            & $Report '[koru] The Wireless debugging screen shows an "IP address & Port" at the top. It is not the pairing port.'
            $answer = ([string](& $Ask '   that IP address & port (blank to stop)')).Trim()
            if ($answer -eq '') { break }
            if (-not (Test-KoruPairAddress $answer)) {
                & $Report '   koru: that is not an IP:port, for example 192.168.1.20:41437.'
                continue
            }
            $connecting = & $Adb -Arguments @('connect', $answer)
            foreach ($line in @($connecting.Lines | ForEach-Object { "$_".Trim() } | Where-Object { $_ })) { & $Report "[koru] adb: $line" }
            & $Wait 1000
            $listing = & $Adb -Arguments @('devices', '-l')
            if ($listing.ExitCode -eq 0) {
                $answerHost = Get-KoruPairHost $answer
                $device = Get-KoruReadyDevices -Lines $listing.Lines |
                    Where-Object { (& $isPhone $_) -or $_.Serial.StartsWith("${answerHost}:") } | Select-Object -First 1
            }
        }
        if ($null -eq $device) { throw 'pair_not_connected' }
        & $Report "[koru] Connected: $($device.Model)"
        & $Report "[koru]   $($device.Serial)"
        return [pscustomobject]@{ ExitCode = 0; Code = 'pair_complete'; Serial = $device.Serial; Model = $device.Model; Paired = $true }
    } catch {
        $code = $_.Exception.Message
        $messages = @{
            pair_device_listing_failed = 'adb could not list devices. Nothing was paired.'
            pair_address_required = 'Give the IP:port from the phone''s pairing dialog: koru.bat pair 192.168.1.20:37215 123456'
            pair_address_invalid = 'The pairing address must be IP:port, for example 192.168.1.20:37215.'
            pair_code_required = 'Give the six-digit code after the address: koru.bat pair 192.168.1.20:37215 123456'
            pair_code_invalid = 'The pairing code is six digits.'
            pair_cancelled = 'Cancelled. Nothing was paired.'
            pair_refused = 'The phone did not accept the pairing. The code is only valid while its dialog is open, and the address is the one in that dialog, not the one at the top of the Wireless debugging screen.'
            pair_not_connected = 'The phone is paired but not connected. Connect it with the address at the top of its Wireless debugging screen: adb connect IP:PORT'
        }
        if (-not $messages.ContainsKey($code)) {
            $code = 'pair_tool_failed'
            $messages[$code] = if ($paired) { 'A tool failed after pairing. Check "koru.bat devices".' } else { 'A tool failed. Nothing was paired.' }
        }
        & $Report "[koru] ${code}: $($messages[$code])"
        $exit = 1
        if ($code -in @('pair_address_required', 'pair_address_invalid', 'pair_code_required', 'pair_code_invalid')) { $exit = 2 }
        return [pscustomobject]@{ ExitCode = $exit; Code = $code; Serial = $null; Model = $null; Paired = $paired }
    }
}

Export-ModuleMember -Function Invoke-KoruPair, Get-KoruMdnsServices, Test-KoruPairAddress
