// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What a machine is made of, each in a word or two, for the card beside its picture. A figure that
//! isn't known is left empty, and has no row.

use guesthouse_core::network::NetworkMode;
use guesthouse_core::store::Machine;
use guesthouse_ui::model::SpecsVm;

/// `m`'s facts; `disk` is the size of its main disk in bytes, where that could be read.
pub fn of(m: &Machine, disk: Option<u64>) -> SpecsVm {
    SpecsVm {
        // Every machine's graphics device on the Mac is Kosmodrom's.
        graphics: "Kosmodrom".into(),
        processor: match m.cores {
            0 => String::new(),
            1 => "1 core".into(),
            cores => format!("{cores} cores"),
        },
        memory: size(m.memory_mb),
        disk: disk.map(|bytes| size(bytes >> 20)).unwrap_or_default(),
        network: match m.network.mode {
            NetworkMode::Nat => "Shared",
            NetworkMode::Bridged => "Bridged",
            NetworkMode::None => "None",
        }
        .into(),
    }
}

/// MiB as people say it: `16 GB`, `1.5 GB`, `512 MB`; empty for none.
fn size(mib: u64) -> String {
    let tenths = (mib.saturating_mul(10).saturating_add(512)) / 1024;
    match mib {
        0 => String::new(),
        1..1024 => format!("{mib} MB"),
        _ if tenths.is_multiple_of(10) => format!("{} GB", tenths / 10),
        _ => format!("{}.{} GB", tenths / 10, tenths % 10),
    }
}

#[cfg(test)]
mod tests {
    use super::size;

    #[test]
    fn a_size_is_as_short_as_it_can_be_said() {
        for (mib, words) in [
            (0, ""),
            (512, "512 MB"),
            (1024, "1 GB"),
            (1536, "1.5 GB"),
            (16 * 1024, "16 GB"),
            (16 * 1024 + 7, "16 GB"),
            (128 * 1024 + 205, "128.2 GB"),
        ] {
            assert_eq!(size(mib), words);
        }
    }
}
