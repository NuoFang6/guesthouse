// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Optional Remote Desktop (RDP) and SSH enablement during unattended guest installs.

use serde::{Deserialize, Serialize};

/// Which remote access services the install should enable inside the guest. Both are off unless
/// turned on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteAccess {
    #[serde(default)]
    pub remote_desktop: bool,
    #[serde(default)]
    pub ssh: bool,
}

/// PowerShell snippet for Windows' first-logon script when RDP or SSH is enabled. Empty when both
/// are off. Remote Desktop asks for Network Level Authentication. SSH's rule takes connections
/// from the machine's own subnet only, which the Mac is on with shared and with bridged
/// networking: it signs in with the account's password, and the rule is for every network profile.
pub fn windows_script(access: RemoteAccess) -> String {
    let mut lines = Vec::new();
    if access.remote_desktop || access.ssh {
        lines.push(
            r#"$record = 'HKLM:\SOFTWARE\Guesthouse\MacSetup'
if (!(Test-Path $record)) { New-Item -Path $record -Force | Out-Null }"#,
        );
    }
    if access.remote_desktop {
        lines.push(r#"if (!(Get-ItemProperty $record -Name Rdp -ErrorAction SilentlyContinue)) {
    $ts = 'HKLM:\SYSTEM\CurrentControlSet\Control\Terminal Server'
    $disabled = @(Get-NetFirewallRule -Group '@FirewallAPI.dll,-28752' | Where-Object Enabled -eq 'False' | ForEach-Object Name)
    Set-ItemProperty $record DisabledRules -Type MultiString -Value ([string[]]$disabled)
    Set-ItemProperty $record Deny -Type DWord -Value ([int](Get-ItemProperty $ts).fDenyTSConnections)
    Set-ItemProperty $record Nla -Type DWord -Value ([int](Get-ItemProperty "$ts\WinStations\RDP-Tcp").UserAuthentication)
    Set-ItemProperty $record Rdp -Type DWord -Value 1
}"#);
        lines.push(
            "Set-ItemProperty -Path 'HKLM:\\System\\CurrentControlSet\\Control\\Terminal Server' -Name 'fDenyTSConnections' -Value 0 -ErrorAction SilentlyContinue",
        );
        lines.push(
            "Set-ItemProperty -Path 'HKLM:\\System\\CurrentControlSet\\Control\\Terminal Server\\WinStations\\RDP-Tcp' -Name 'UserAuthentication' -Value 1 -ErrorAction SilentlyContinue",
        );
        // The group by its resource name: its display name is "Remotedesktop" in a German Windows,
        // and a rule asked for by that name alone stayed off there.
        lines.push("Enable-NetFirewallRule -Group '@FirewallAPI.dll,-28752' -ErrorAction SilentlyContinue");
    }
    if access.ssh {
        lines.push(
            "try { if (-not (Get-Service sshd -ErrorAction SilentlyContinue)) { Set-ItemProperty $record AddedSsh -Type DWord -Value 1; Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0 -ErrorAction SilentlyContinue | Out-Null }; Set-Service -Name sshd -StartupType Automatic -ErrorAction SilentlyContinue; Start-Service sshd -ErrorAction SilentlyContinue; if (-not (Get-NetFirewallRule -Name 'Guesthouse-OpenSSH-In' -ErrorAction SilentlyContinue)) { New-NetFirewallRule -Name 'Guesthouse-OpenSSH-In' -DisplayName 'OpenSSH Server (TCP-In)' -Enabled True -Direction Inbound -Protocol TCP -Action Allow -LocalPort 22 -RemoteAddress LocalSubnet -ErrorAction SilentlyContinue | Out-Null } } catch {}",
        );
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_script_is_empty_when_both_are_off_and_contains_commands_when_on() {
        assert_eq!(windows_script(RemoteAccess::default()), "");
        let rdp = windows_script(RemoteAccess { remote_desktop: true, ssh: false });
        assert!(rdp.contains("fDenyTSConnections"));
        assert!(rdp.contains("-Group '@FirewallAPI.dll,-28752'"), "the group in every language");
        assert!(!rdp.contains("-DisplayGroup"), "a display name is one language's");
        assert!(rdp.contains("'UserAuthentication' -Value 1"), "Network Level Authentication");
        assert!(!rdp.contains("OpenSSH"));
        let ssh = windows_script(RemoteAccess { remote_desktop: false, ssh: true });
        assert!(ssh.contains("OpenSSH.Server"));
        assert!(ssh.contains("Start-Service sshd"));
        assert!(ssh.contains("-LocalPort 22 -RemoteAddress LocalSubnet"), "not from beyond the subnet");
        assert!(!ssh.contains("fDenyTSConnections"));
    }
}
