//! What runs a machine: Hyper-V, or Guesthouse's own VMM, `guesthouse-vmm`. The second is new, and only
//! runs a machine whose person turned it on.

use crate::HyperV;
use serde::{Deserialize, Deserializer, Serialize};

/// What runs a machine, in the word the Linux host has for its own VMM too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VmmBackend {
    /// Through Windows' Host Compute System.
    #[default]
    HyperV,
    Native,
}

impl VmmBackend {
    /// Whether it needn't be written down, as leaving it out says the same.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Reads one this version doesn't know as Hyper-V. A machine whose settings don't read would be left
    /// out of the list.
    pub fn or_hyper_v<'de, D: Deserializer<'de>>(reader: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(reader)?;
        Ok(serde_json::from_value(value).unwrap_or_default())
    }
}

/// Whether this PC can run a machine on Guesthouse's own VMM. A service from before it doesn't say,
/// which reads as not.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NativeVmm {
    pub available: bool,
    /// Why not, in words for the person. A service that runs no machine on it on any PC says nothing here, and then
    /// the app doesn't show it.
    #[serde(default)]
    pub reason: Option<String>,
    /// Where Windows' feature that it runs on stands, in the cases that Hyper-V's has. It isn't said where a part of
    /// the VMM isn't installed, as turning the feature on wouldn't help there.
    #[serde(default, deserialize_with = "crate::hyper_v_or_unsaid", skip_serializing_if = "is_unsaid")]
    pub platform: HyperV,
}

fn is_unsaid(platform: &HyperV) -> bool {
    *platform == HyperV::Unsaid
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Answer, MachineSettings};
    use serde_json::{Value, json};

    fn settings(backend: Option<Value>) -> MachineSettings {
        let mut sent =
            json!({"memory_mb": 4096, "processors": 2, "card": {"card": "none"}, "nvapi_wrapper": true});
        if let Some(backend) = backend {
            sent["vmm_backend"] = backend;
        }
        serde_json::from_value(sent).unwrap()
    }

    #[test]
    fn a_machine_runs_on_hyper_v_unless_its_settings_say_the_other_word() {
        assert_eq!(settings(None).vmm_backend, VmmBackend::HyperV, "an older app says nothing");
        assert_eq!(settings(Some(json!("native"))).vmm_backend, VmmBackend::Native);
        for unknown in [json!("auto"), json!(null), json!({"kind": "native"})] {
            assert_eq!(settings(Some(unknown)).vmm_backend, VmmBackend::HyperV);
        }
    }

    #[test]
    fn only_a_backend_that_was_chosen_is_sent() {
        let sent = |settings: &MachineSettings| serde_json::to_value(settings).unwrap();
        assert_eq!(sent(&settings(None)).get("vmm_backend"), None);
        assert_eq!(sent(&settings(Some(json!("native"))))["vmm_backend"], json!("native"));
    }

    #[test]
    fn a_service_from_before_it_has_no_native_vmm() {
        let older = json!({"answer": "status", "version": "0.1.0", "machines": [], "cards": []});
        let Answer::Status { native_vmm, .. } = serde_json::from_value(older).unwrap() else {
            panic!("a status")
        };
        assert!(!native_vmm.available);
        assert_eq!(native_vmm.platform, HyperV::Unsaid);
    }

    #[test]
    fn where_windows_feature_stands_is_only_sent_where_it_is_known() {
        let sent = |platform| serde_json::to_value(NativeVmm { platform, ..NativeVmm::default() }).unwrap();
        assert_eq!(sent(HyperV::Unsaid), json!({"available": false, "reason": null}));
        assert_eq!(sent(HyperV::Off)["platform"], json!({"state": "off"}));
        // A case that this version doesn't know.
        let newer = json!({"available": false, "reason": "x", "platform": {"state": "sideways"}});
        assert_eq!(serde_json::from_value::<NativeVmm>(newer).unwrap().platform, HyperV::Unsaid);
    }
}
