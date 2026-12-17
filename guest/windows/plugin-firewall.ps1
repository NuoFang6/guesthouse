# Sent by the host through the agent at each start of a machine that has plugins, with $wanted set
# above it: the rules Windows' firewall keeps for the plugins' TCP ports, as Base64 of a JSON list of
# objects with a Name and a Port. The host makes the list from the plugins' manifests, and nothing of a
# plugin's is put into this script as text.
#
# Each rule lets in TCP to its port from 10.0.2.2, the host's end of QEMU's user network, and from
# nothing else, in every profile, as the helpers' rules do. A rule of this kind that isn't on the list,
# or that has been changed, goes, so a plugin turned off or removed loses its rule at the next start.
# Rules are found by their names, which start with Guesthouse's own words and never change with
# Windows' language. The agent runs this in the scope of its own loop, so it runs in a scope of its own.
& {
    $prefix = 'guesthouse-plugin.'
    $from = '10.0.2.2'
    try {
        $want = @{}
        $text = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($wanted))
        # Windows PowerShell 5.1 gives a JSON list as one object, which foreach goes through all the same.
        $list = ConvertFrom-Json $text
        foreach ($rule in $list) {
            if ($rule) { $want[$prefix + $rule.Name] = [int]$rule.Port }
        }
        $changed = 0
        # Filter locally as in plugin-payload.ps1. A failed query must not create duplicate rules.
        foreach ($found in @(Get-NetFirewallRule -ErrorAction Stop)) {
            if ($found.DisplayName -notlike "$prefix*") { continue }
            $name = $found.DisplayName
            $port = $want[$name]
            $ports = Get-NetFirewallPortFilter -AssociatedNetFirewallRule $found
            $addresses = Get-NetFirewallAddressFilter -AssociatedNetFirewallRule $found
            $right = $port -and "$($found.Enabled)" -eq 'True' -and "$($found.Direction)" -eq 'Inbound' -and
                "$($found.Action)" -eq 'Allow' -and "$($found.Profile)" -eq 'Any' -and
                "$($ports.Protocol)" -eq 'TCP' -and "$($ports.LocalPort)" -eq "$port" -and
                "$($addresses.RemoteAddress)" -eq $from
            if ($right) {
                $want.Remove($name)
            } else {
                Remove-NetFirewallRule -InputObject $found -ErrorAction Stop
                $changed++
            }
        }
        foreach ($name in @($want.Keys)) {
            New-NetFirewallRule -DisplayName $name -Direction Inbound -Protocol TCP -LocalPort $want[$name] -RemoteAddress $from -Profile Any -Action Allow -ErrorAction Stop | Out-Null
            $changed++
        }
        if ($changed) { "changed $changed" } else { 'kept' }
    } catch {
        "FAILED plugin firewall: $($_.Exception.Message)"
    }
}
