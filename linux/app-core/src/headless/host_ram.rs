//! `host-ram`: what this PC is for, a desktop or a server, and what that leaves its machines.

use crate::context::Context;
use crate::failure::Result;
use crate::host::{GIB, HostUse, RamOffer, host_use, set_host_use, total_ram};
use std::io::Write;

pub(super) fn run(context: &Context, word: Option<&str>, out: &mut dyn Write) -> Result<()> {
    if let Some(host) = word.and_then(HostUse::from_word) {
        set_host_use(context, host)?;
    }
    let host = host_use(context);
    let offer = RamOffer::new(total_ram(context), 0, host);
    writeln!(
        out,
        "This PC is a {}. Of its {} GiB of RAM it keeps {:.1} GiB for itself, so a GPU machine on its own \
         can have up to {} GiB.",
        host.word(),
        offer.total / GIB,
        offer.keeps as f64 / GIB as f64,
        offer.limit_gib()
    )?;
    Ok(())
}
