use super::*;
use crate::host::{HostUse, host_use};

fn pc_with_30_gib(scratch: &Scratch) -> Context {
    let mut context = scratch_context(scratch);
    context.ram_limit = None;
    context.meminfo = scratch.write("meminfo", "MemTotal: 31457280 kB\nMemAvailable: 26214400 kB\n");
    context
}

#[test]
fn host_ram_says_which_this_pc_is_and_changes_it() {
    let scratch = Scratch::new();
    let context = pc_with_30_gib(&scratch);
    let desktop = "This PC is a desktop. Of its 30 GiB of RAM it keeps 7.5 GiB for itself, so a GPU machine on its \
                   own can have up to 20 GiB.\n";
    let server = "This PC is a server. Of its 30 GiB of RAM it keeps 3.0 GiB for itself, so a GPU machine on its \
                  own can have up to 25 GiB.\n";
    assert_eq!(said(&context, "host-ram"), (desktop.to_owned(), Ok(())));
    assert_eq!(said(&context, "host-ram server"), (server.to_owned(), Ok(())));
    assert_eq!(host_use(&context), HostUse::Server);
    assert_eq!(said(&context, "host-ram"), (server.to_owned(), Ok(())), "it stays");
    assert_eq!(said(&context, "host-ram Desktop"), (desktop.to_owned(), Ok(())));
}

#[test]
fn a_server_lets_a_machine_have_ram_a_desktop_would_keep() {
    let scratch = Scratch::new();
    let context = pc_with_30_gib(&scratch);
    make(&context, "work", "Office PC", Kind::Windows);
    assert!(said(&context, "set work ram 24").1.is_err());
    said(&context, "host-ram server").1.unwrap();
    assert_eq!(said(&context, "set work ram 24").1, Ok(()));
}

#[test]
fn another_word_changes_nothing() {
    assert!(usage_of("host-ram laptop").contains("host-ram takes desktop or server"));
    assert!(usage_of("host-ram server now").contains("host-ram takes desktop or server"));
}
