//! The rules Windows' firewall keeps for the plugins' TCP ports (windows/plugin-firewall.ps1), which
//! the Linux host sends at each start of a machine with plugins. Windows Firewall is stood in for by
//! functions, which are found before the cmdlets of the same names, so nothing here reads or changes
//! this PC's firewall.

use crate::{Said, run, shell};
use std::fs;

/// The stand-ins. `$rules` holds each rule by its name, and `$refuse` makes a new rule fail.
const FIREWALL: &str = "
    $rules = [ordered]@{}
    $refuse = $false
    function Add-Rule([string]$Name, [string]$Port, [string]$Remote = '10.0.2.2', [string]$Where = 'Any') {
        $rules[$Name] = [pscustomobject]@{ DisplayName = $Name; Port = $Port; Remote = $Remote; Profile = $Where
            Enabled = 'True'; Direction = 'Inbound'; Action = 'Allow'; Protocol = 'TCP' } }
    function Get-NetFirewallRule { [CmdletBinding()] param([string]$DisplayName)
        if ($failQuery) { Write-Error -Category PermissionDenied 'query denied' }
        if ($DisplayName -and -not $rules.Count) { Write-Error -Category ObjectNotFound 'no matching rules' }
        foreach ($found in @($rules.Values)) { if (-not $DisplayName -or $found.DisplayName -like $DisplayName) { $found } } }
    function Get-NetFirewallPortFilter { [CmdletBinding()] param($AssociatedNetFirewallRule)
        [pscustomobject]@{ Protocol = $AssociatedNetFirewallRule.Protocol; LocalPort = $AssociatedNetFirewallRule.Port } }
    function Get-NetFirewallAddressFilter { [CmdletBinding()] param($AssociatedNetFirewallRule)
        [pscustomobject]@{ RemoteAddress = $AssociatedNetFirewallRule.Remote } }
    function Remove-NetFirewallRule { [CmdletBinding()] param($InputObject) $rules.Remove($InputObject.DisplayName) }
    function New-NetFirewallRule { [CmdletBinding()] param([string]$DisplayName, [string]$Direction, [string]$Protocol,
            [string]$LocalPort, [string]$RemoteAddress, [string]$Profile, [string]$Action)
        if ($refuse) { throw 'refused' }
        Add-Rule $DisplayName $LocalPort $RemoteAddress $Profile
        [pscustomobject]@{ DisplayName = $DisplayName } }
    function Show-Rules { foreach ($found in $rules.Values) { \"rule $($found.DisplayName) $($found.Port) from $($found.Remote) $($found.Profile)\" } }
";

/// Runs `before`, then the script with `wanted` as the host's list, as many times as `times`, and then
/// says the rules.
fn rules_after(shell: &str, before: &str, wanted: &str, times: usize) -> Said {
    let script = fs::read_to_string(crate::guest_script("plugin-firewall.ps1")).unwrap();
    let runs = vec![script.as_str(); times].join("\n");
    run(
        shell,
        &format!(
            "{FIREWALL}
            {before}
            $wanted = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes('{wanted}'))
            {runs}
            Show-Rules"
        ),
    )
}

#[test]
fn the_rules_become_the_hosts_list_and_nothing_else_is_touched() {
    let Some(shell) = shell() else { return };
    let before = "Add-Rule 'gpupv-files' '8767'
        Add-Rule 'guesthouse-plugin.bridge.bulk' '43241'
        Add-Rule 'guesthouse-plugin.old.gone' '6000'
        Add-Rule 'guesthouse-plugin.echo.data' '5000' 'Any'";
    let wanted = r#"[{"Name":"bridge.bulk","Port":43241},{"Name":"echo.data","Port":5000}]"#;
    let said = rules_after(shell, before, wanted, 2);
    assert_eq!(said.code, Some(0), "{said}");
    assert_eq!(
        said.lines(),
        [
            "changed 3",
            "kept",
            "rule gpupv-files 8767 from 10.0.2.2 Any",
            "rule guesthouse-plugin.bridge.bulk 43241 from 10.0.2.2 Any",
            "rule guesthouse-plugin.echo.data 5000 from 10.0.2.2 Any",
        ],
        "{said}"
    );
}

#[test]
fn an_empty_list_takes_every_plugins_rule_away() {
    let Some(shell) = shell() else { return };
    let before = "Add-Rule 'guesthouse-plugin.bridge.bulk' '43241'\nAdd-Rule 'gpupv-agent' '8765'";
    let said = rules_after(shell, before, "[]", 1);
    assert_eq!(said.lines(), ["changed 1", "rule gpupv-agent 8765 from 10.0.2.2 Any"], "{said}");
}

#[test]
fn a_rule_windows_refuses_is_said() {
    let Some(shell) = shell() else { return };
    let said = rules_after(shell, "$refuse = $true", r#"[{"Name":"bridge.bulk","Port":43241}]"#, 1);
    assert_eq!(said.lines(), ["FAILED plugin firewall: refused"], "{said}");
}

#[test]
fn an_empty_firewall_is_valid_but_a_failed_query_must_not_add_rules() {
    let Some(shell) = shell() else { return };
    let said = rules_after(shell, "", "[]", 1);
    assert_eq!(said.lines(), ["kept"], "{said}");
    let said = rules_after(shell, "$failQuery = $true", r#"[{"Name":"bridge.bulk","Port":43241}]"#, 1);
    assert_eq!(said.lines(), ["FAILED plugin firewall: query denied"], "{said}");
}
