use guesthouse_plugins_core::{Capability, Run, read_plugin};
use std::path::Path;

#[test]
fn example_requests_only_lifecycle_events() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/example");
    let manifest = read_plugin(&folder).unwrap();
    assert_eq!(manifest.run(), Run::Program("bin/example"));
    assert_eq!(manifest.capabilities(), [Capability::Events]);
    assert!(folder.join("bin/example").is_file());
}
