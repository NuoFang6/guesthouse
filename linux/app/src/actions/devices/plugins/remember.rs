//! Only a deliberate click records trust. An unsigned package is trusted
//! byte-for-byte. Signed updates must match the original Ed25519 publisher
//! and the complete set of requested permissions on this machine.
use guesthouse_app_core::{context::Context, machine::Machine};
use guesthouse_plugins_core::{Manifest, folder_sha256, publisher_digest};
use ring::{
    digest::{SHA256, digest},
    signature::{ED25519, UnparsedPublicKey},
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(super) fn file(context: &Context, machine: &Machine, id: &str) -> PathBuf {
    let name = format!("{}\0{}", machine.id, id);
    let hash = digest(&SHA256, name.as_bytes());
    let slug: String = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    context.paths.config.join("plugin-approvals").join(format!("{slug}.json"))
}

fn publisher(root: &Path) -> Option<Vec<u8>> {
    let path = root.join("publisher.ed25519");
    let m = fs::symlink_metadata(&path).ok()?;
    if !m.is_file() || m.len() != 96 {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if bytes.len() != 96 {
        return None;
    }
    let (key, sig) = bytes.split_at(32);
    let value = publisher_digest(root).ok()?;
    UnparsedPublicKey::new(&ED25519, key)
        .verify(format!("Guesthouse plugin v1\n{value}\n").as_bytes(), sig)
        .ok()?;
    Some(key.to_vec())
}

fn grant(vm: &str, manifest: &Manifest, root: &Path, hash: &str) -> Option<Value> {
    let mut scope = serde_json::to_value(manifest).ok()?;
    for name in ["name", "description", "version", "setting", "needs_guesthouse"] {
        scope.as_object_mut()?.remove(name);
    }
    let identity = match publisher(root) {
        Some(key) => json!({"publisher":key}),
        None => json!({"exact":hash}),
    };
    // Bind to the snapshot reviewed by the UI, including the signature itself.
    if folder_sha256(root).ok()? != hash {
        return None;
    }
    Some(json!({"machine":vm,"plugin":manifest.id,"identity":identity,"scope":scope}))
}

pub(super) fn approved(context: &Context, machine: &Machine, m: &Manifest, root: &Path, hash: &str) -> bool {
    let path = file(context, machine, &m.id);
    if !fs::symlink_metadata(&path).is_ok_and(|p| p.is_file() && p.len() <= 65536) {
        return false;
    }
    let Some(saved) = fs::read(path).ok().and_then(|v| serde_json::from_slice::<Value>(&v).ok()) else {
        return false;
    };
    grant(&machine.id, m, root, hash).is_some_and(|g| g == saved)
}

pub(super) fn save(context: &Context, machine: &Machine, id: &str, hash: &str) -> Result<(), String> {
    let listing = super::listing(context);
    let entry = listing.find(id).ok_or("The plugin was removed")?;
    let g = grant(&machine.id, &entry.manifest, &entry.folder, hash)
        .ok_or("The plugin changed. Review it again.")?;
    guesthouse_basics::json_file::write_json_bounded(&file(context, machine, id), &g, 65536)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::{
        rand::SystemRandom,
        signature::{Ed25519KeyPair, KeyPair},
    };
    #[test]
    fn binds_publisher_permissions_vm_and_bytes() {
        let d = std::env::temp_dir().join(format!("guesthouse-approval-test-{}", std::process::id()));
        fs::create_dir(&d).unwrap();
        let path = d.join("plugin.toml");
        let mut m: Manifest = serde_json::from_value(json!({
            "api": 1,
            "id": "watcher",
            "name": "Watcher",
            "version": "1",
            "run": "host",
            "capabilities": ["events"]
        }))
        .unwrap();
        let pair = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(pair.as_ref()).unwrap();
        let sign = || {
            let text = format!("Guesthouse plugin v1\n{}\n", publisher_digest(&d).unwrap());
            let sig = pair.sign(text.as_bytes());
            fs::write(d.join("publisher.ed25519"), [pair.public_key().as_ref(), sig.as_ref()].concat())
                .unwrap();
            folder_sha256(&d).unwrap()
        };
        fs::write(&path, b"one").unwrap();
        let a = sign();
        let g = grant("w11", &m, &d, &a).unwrap();
        fs::write(&path, b"two").unwrap();
        assert!(grant("w11", &m, &d, &a).is_none());
        let altered = folder_sha256(&d).unwrap();
        assert_ne!(grant("w11", &m, &d, &altered).unwrap(), g);
        let b = sign();
        m.version = "2".to_owned();
        assert_eq!(grant("w11", &m, &d, &b).unwrap(), g);
        assert_ne!(grant("other", &m, &d, &b).unwrap(), g);
        let other = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let other = Ed25519KeyPair::from_pkcs8(other.as_ref()).unwrap();
        let text = format!("Guesthouse plugin v1\n{}\n", publisher_digest(&d).unwrap());
        let sig = other.sign(text.as_bytes());
        fs::write(d.join("publisher.ed25519"), [other.public_key().as_ref(), sig.as_ref()].concat()).unwrap();
        assert_ne!(grant("w11", &m, &d, &folder_sha256(&d).unwrap()).unwrap(), g);
        assert_eq!(sign(), b);
        m.capabilities.push("screen".into());
        assert_ne!(grant("w11", &m, &d, &b).unwrap(), g);
        fs::remove_file(d.join("publisher.ed25519")).unwrap();
        let c = folder_sha256(&d).unwrap();
        let u = grant("w11", &m, &d, &c).unwrap();
        fs::write(&path, b"three").unwrap();
        assert_ne!(grant("w11", &m, &d, &folder_sha256(&d).unwrap()).unwrap(), u);
        fs::remove_dir_all(d).unwrap();
    }
}
