// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The Kosm-Bus services by name, as `--kosm-bus` lists them.

use kosm_bus_host::{
    KOSM_BUS_HOST_SVC_AUDIO, KOSM_BUS_HOST_SVC_FS, KOSM_BUS_HOST_SVC_INPUT, KOSM_BUS_HOST_SVC_MEMCTRL,
    KOSM_BUS_HOST_SVC_NET, KOSM_BUS_HOST_SVC_STREAM,
};

/// Parse a Kosm-Bus service specification string (e.g. `"input+stream+fs+net+audio"`).
pub fn parse_kosm_bus_services(spec: &str) -> Result<u32, String> {
    parse_service_mask(spec)
}

/// Parse a Kosm-Bus service bitmask from a delimited list of service names
/// (`input`, `fs`, `stream`, `net`, `audio`, `memctrl`).
pub fn parse_service_mask(spec: &str) -> Result<u32, String> {
    let mut mask = 0u32;
    for token in spec.split(['+', ',', ':', '|', ' ', '\t']).filter(|s| !s.is_empty()) {
        match token {
            "input" => mask |= KOSM_BUS_HOST_SVC_INPUT,
            "fs" => mask |= KOSM_BUS_HOST_SVC_FS,
            "stream" => mask |= KOSM_BUS_HOST_SVC_STREAM,
            "net" => mask |= KOSM_BUS_HOST_SVC_NET,
            "audio" => mask |= KOSM_BUS_HOST_SVC_AUDIO,
            "memctrl" => mask |= KOSM_BUS_HOST_SVC_MEMCTRL,
            other => {
                return Err(format!(
                    "kosm-bus: unknown service '{other}' (expected input, fs, stream, net, audio, memctrl)"
                ));
            }
        }
    }
    Ok(mask)
}
