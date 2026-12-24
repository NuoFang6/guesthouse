// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The lines that the console log leaves out.

use super::*;
use std::path::PathBuf;

const TEXT: &str = "guesthouse: ctl ";

struct Guest {
    uart: Com1Serial,
    path: PathBuf,
    _dir: tempfile::TempDir,
}

impl Guest {
    fn new(most: u64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("console.log");
        let uart = Com1Serial::new_with_cap(Arc::new(Lines::default()), Some(&path), most).unwrap();
        uart.leave_out_of_log(TEXT);
        Self { uart, path, _dir: dir }
    }

    fn says(&self, words: &str) {
        for byte in words.bytes() {
            self.uart.pio_write(0, 1, u32::from(byte));
        }
    }

    fn log(&self) -> String {
        self.uart.flush();
        fs::read_to_string(&self.path).unwrap()
    }
}

#[test]
fn the_answers_of_the_remote_views_channel_arent_kept_in_the_consoles_log() {
    let guest = Guest::new(1 << 20);
    guest.says("first\r\nguesthouse: ctl answer 1 0 1/1 abcd\r\nguesthouse: address: 10.0.2.15\r\n");
    guest.says("guesthouse: ctl failed 2 busy\nguesthouse: ctl \nguesthouse: ctl ask 3 status\n");
    // Behind something else on its line too, and behind what only looks like it.
    guest.says("> guesthouse: ctl answer 4 0 1/1 abcd\nguesguesthouse: ctl answer 5 0 1/1 abcd\n\nlast\n");
    let kept = "first\r\nguesthouse: address: 10.0.2.15\r\n> \ngues\n\nlast\n";
    assert_eq!(guest.log(), kept);

    // Without a text, all is kept.
    guest.uart.leave_out_of_log("");
    guest.says("guesthouse: ctl answer\n");
    assert_eq!(guest.log(), format!("{kept}guesthouse: ctl answer\n"));
}

#[test]
fn an_answer_that_comes_in_pieces_isnt_kept_in_the_consoles_log() {
    let guest = Guest::new(1 << 20);
    for piece in "guesthouse: ctl answer 1 0 1/1 abcd".chars() {
        guest.says(&piece.to_string());
        assert_eq!(guest.log(), "", "{piece:?}");
    }
    guest.says("\nguest");
    assert_eq!(guest.log(), "", "it could be the next one");
    guest.says("s\n");
    assert_eq!(guest.log(), "guests\n");
}

#[test]
fn an_answer_that_is_cut_off_isnt_kept_in_the_consoles_log() {
    for cut in ["guesthouse: ctl answer 1 0 1/2 ab", "guesthouse: ctl ", "guesthouse: c"] {
        // The guest restarts in the middle of it. What the next one says is all kept.
        let guest = Guest::new(1 << 20);
        guest.says("before\n");
        guest.says(cut);
        guest.uart.reset();
        guest.says("SeaBIOS\n");
        assert_eq!(guest.log(), "before\nSeaBIOS\n", "{cut:?}");
        // The VMM ends in the middle of it.
        guest.says(cut);
        let Guest { uart, path, _dir } = guest;
        drop(uart);
        assert_eq!(fs::read_to_string(path).unwrap(), "before\nSeaBIOS\n", "{cut:?}");
    }
}

#[test]
fn answers_without_end_fill_nothing() {
    let most = 4096;
    let guest = Guest::new(most);
    guest.says("before\n");
    for _ in 0..2000 {
        guest.says("guesthouse: ctl answer 1 0 1/1 abcd\n");
    }
    // Nor does one that never ends.
    guest.says("guesthouse: ctl answer ");
    for _ in 0..2000 {
        guest.says("abcdefghijklmnopqrstuvwxyz");
    }
    assert_eq!(guest.log(), "before\n");
    guest.says("\nafter\n");
    assert_eq!(guest.log(), "before\nafter\n");
    // Where something is kept of each line, the log still has its size.
    for _ in 0..4000 {
        guest.says("> guesthouse: ctl answer\n");
    }
    let log = guest.log();
    assert!(log.len() as u64 <= most && !log.contains("ctl"), "{log}");
}
