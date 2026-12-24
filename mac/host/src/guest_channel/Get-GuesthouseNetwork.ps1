# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
# Usage: sent by the Mac through the helper's `report` to read network traffic (bytes a second).
# It only reads. Loopback is Windows talking to itself and is left out.
function Get-GuesthouseNetBytes {
    $sum = [long]0
    foreach ($card in [Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces()) {
        if ($card.NetworkInterfaceType -eq 'Loopback' -or $card.OperationalStatus -ne 'Up') { continue }
        $counts = try { $card.GetIPStatistics() } catch { try { $card.GetIPv4Statistics() } catch { $null } }
        if ($null -ne $counts) { $sum += $counts.BytesReceived + $counts.BytesSent }
    }
    $sum
}
try {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $before = Get-GuesthouseNetBytes
    Start-Sleep -Milliseconds 1000
    $elapsed = [Math]::Max(1, $watch.ElapsedMilliseconds)
    $rate = [long][Math]::Max(0, ((Get-GuesthouseNetBytes) - $before) * 1000 / $elapsed)
    "guesthouse-net: $rate"
} catch { 'guesthouse-net: failed' }
