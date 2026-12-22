# The host supplies a validated queue URI and a fresh 128-bit ID for each addition.
# Windows can use an opaque WSD port for an IPP printer. Never infer its URL from that port.
param([string]$Operation, [string]$TargetUri, [string]$Receipt)
$ErrorActionPreference = 'Stop'

function Get-QueueName([string]$Address, [string]$Id) {
    $leaf = $Address.Split('/')[-1]
    "$leaf (Guesthouse $($Id.Substring(0, 8)))"
}

function Get-ManagedQueue($Printers) {
    foreach ($printer in $Printers) {
        $parts = ([string]$printer.Comment).Split('|')
        if ($parts.Count -ne 4 -or $parts[0] -cne 'Guesthouse IPPS v1' -or
            $parts[1] -cnotmatch '^[0-9a-f]{32}$' -or !$parts[3] -or
            $printer.PortName -cne $parts[3] -or
            $printer.Name -cne (Get-QueueName $parts[2] $parts[1])) { continue }
        [pscustomobject]@{ Id = $parts[1]; Uri = $parts[2]; Queue = $printer }
    }
}

$attempted = $false
try {
    $printers = @(Get-Printer -ErrorAction Stop)
    $managed = @(Get-ManagedQueue $printers)
    if ($Operation -ceq 'list') {
        $rows = @('queues') + @($managed | ForEach-Object { "$($_.Id) $($_.Uri)" })
        $rows -join "`n"
        return
    }

    if ($Receipt -cnotmatch '^[0-9a-f]{32}$' -or !$TargetUri) { 'changed'; return }
    $name = Get-QueueName $TargetUri $Receipt
    if ($Operation -ceq 'add') {
        if (-not (Get-Command Add-Printer).Parameters.ContainsKey('IppURL')) { 'unsupported'; return }
        if (($printers | Where-Object Name -eq $name) -or
            ($managed | Where-Object Uri -ceq $TargetUri)) { 'changed'; return }
        # From here the name is ours: nothing had it a moment ago, and it carries the new receipt.
        $attempted = $true
        Add-Printer -IppURL $TargetUri -Name $name -ErrorAction Stop
        # An IPP driver may supply its own comment during installation. Tag only the new named queue.
        $created = @(Get-Printer | Where-Object Name -ceq $name)
        if ($created.Count -ne 1 -or !$created[0].PortName) { 'unconfirmed'; return }
        $tag = "Guesthouse IPPS v1|$Receipt|$TargetUri|$($created[0].PortName)"
        Set-Printer -InputObject $created[0] -Comment $tag -ErrorAction Stop
        $verified = @(Get-ManagedQueue @(Get-Printer) | Where-Object Id -ceq $Receipt)
        if ($verified.Count -eq 1 -and $verified[0].Uri -ceq $TargetUri) { 'added' }
        else { 'unconfirmed' }
        return
    }

    if ($Operation -cne 'remove') { 'changed'; return }
    $match = @($managed | Where-Object Id -ceq $Receipt)
    if ($match.Count -ne 1 -or $match[0].Uri -cne $TargetUri) { 'changed'; return }
    $queue = $match[0].Queue
    if ($queue.Shared -or $queue.Published -or $queue.JobCount -ne 0) { 'busy'; return }
    Remove-Printer -InputObject $queue -Confirm:$false -ErrorAction Stop
    if (Get-Printer | Where-Object Name -eq $name) { 'unconfirmed' }
    else { 'removed' }
} catch {
    # A half-made queue has no tag, so the app could neither list nor remove it. Remove the one
    # this call made, by its exact name, and nothing else.
    if ($attempted) {
        try {
            @(Get-Printer | Where-Object Name -eq $name) | ForEach-Object {
                Remove-Printer -InputObject $_ -Confirm:$false -ErrorAction Stop
            }
        } catch { }
    }
    'failed'
}
