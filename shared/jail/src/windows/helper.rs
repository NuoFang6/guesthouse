//! What a jail gives a program that does one thing for a machine and reads what its guest says, such as its TPM.
//!
//! As for a machine's own program, each machine's has a container of its own that Windows keeps nothing of, see
//! [`super::machine`]. It has no capability but the one that every start has for itself, see
//! [`super::own_access`]. If it needs a file, whoever starts it opens that and hands it down with
//! [`Jail::spawn_with`], and so no file's access list has to name the container.

use super::{Jail, Runs};

impl Jail {
    /// A jail for what `does` something for the machine `id`. The word is a short one in small letters, and the
    /// id the one of [`Jail::for_machine`], or any other that is this machine's alone: two with the same are in one
    /// container, and what is opened to that is open to both.
    pub fn for_helper(does: &'static str, id: u128) -> Self {
        Jail { runs: Runs::Helper, ..Jail::new(&container_name(does, id)) }
    }
}

fn container_name(does: &str, id: u128) -> String {
    format!("guesthouse.{does}.{id:032x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_helpers_container_is_neither_its_machines_nor_another_helpers() {
        let of = |jail: Jail| jail.pipe("x").unwrap();
        let all = [
            of(Jail::for_helper("tpm", 1)),
            of(Jail::for_helper("tpm", 2)),
            of(Jail::for_helper("net", 1)),
            of(Jail::for_machine(1, 0)),
        ];
        for (n, one) in all.iter().enumerate() {
            assert!(!all[..n].contains(one), "{one}");
        }
        assert!(container_name("tpm", u128::MAX).len() <= 64);
    }
}
