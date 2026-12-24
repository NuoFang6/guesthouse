//! A machine's network and its port forwards.

/// Single port-forwarding rule in Network settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PortForwardVm {
    pub id: String,
    pub protocol: String,
    pub host_port: String,
    pub guest_port: String,
}

/// Network mode and port forwarding state for a machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkDraftVm {
    pub enabled: bool,
    pub selected_mode: String,
    pub modes: Vec<(String, String)>,
    pub forwards: Vec<PortForwardVm>,
    pub new_host_port: String,
    pub new_guest_port: String,
    pub new_protocol: String,
    pub hyper_v_needed: bool,
    pub restart_pending: bool,
    pub hyper_v_note: Option<String>,
    pub hyper_v_busy: bool,
    /// Whether it can't be turned on yet, nor Windows restarted, as another feature is being turned on.
    pub hyper_v_waits: bool,
    pub forwards_problem: Option<String>,
    pub dirty: bool,
    pub saving: bool,
    pub can_edit: bool,
}
