// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use std::ffi::OsString;
use std::sync::mpsc;

use super::*;
use crate::error::VmmError;
use crate::os::pipe_tests::{Client, new_name};
use crate::os::serve_pipe;
use crate::traits::MsiMessage;

/// Far more than anything here takes, also on a busy PC.
const LIMIT: Duration = Duration::from_secs(30);

struct NoLines;

impl IrqChip for NoLines {
    fn set_irq_line(&self, _irq: u32, _level: bool) -> Result<(), VmmError> {
        Ok(())
    }

    fn send_msi_message(&self, _msg: MsiMessage) -> Result<(), VmmError> {
        panic!("unexpected MSI")
    }
}

fn serve() -> (Arc<Com1Serial>, OsString, Com1SerialPipe) {
    let uart = Arc::new(Com1Serial::new(Arc::new(NoLines), None).unwrap());
    let name = new_name();
    let pipe = uart.attach_pipe(serve_pipe(&name, SERIAL_PIPE_ENDS).unwrap()).unwrap();
    (uart, name, pipe)
}

fn wait_for(mut ready: impl FnMut() -> bool) {
    let started = Instant::now();
    while !ready() {
        assert!(started.elapsed() < LIMIT);
        thread::sleep(Duration::from_millis(1));
    }
}

fn guest_says(uart: &Com1Serial, words: &[u8]) {
    for &byte in words {
        uart.pio_write(0, 1, u32::from(byte));
    }
}

/// What the guest reads until it is `len` bytes.
fn guest_reads(uart: &Com1Serial, len: usize) -> Vec<u8> {
    let mut read = Vec::new();
    wait_for(|| {
        while uart.rx_pending() > 0 {
            read.push(uart.pio_read(0, 1) as u8);
        }
        read.len() >= len
    });
    read
}

#[test]
fn a_console_goes_both_ways_and_to_everybody() {
    let (uart, name, pipe) = serve();
    let (mut one, mut two) = (Client::connect(&name), Client::connect(&name));
    wait_for(|| pipe.client_count() == 2);
    guest_says(&uart, b"login: ");
    assert_eq!(one.hear(7).unwrap(), b"login: ");
    assert_eq!(two.hear(7).unwrap(), b"login: ");
    two.say("root\n");
    assert_eq!(guest_reads(&uart, 5), b"root\n");

    // What is pasted waits until the guest gets to it, all of it.
    let pasted: String = (0..5000).map(|n| char::from(b'a' + (n % 26) as u8)).collect();
    one.say(&pasted);
    assert_eq!(guest_reads(&uart, pasted.len()), pasted.as_bytes());

    // The guest's last words are still heard after the end.
    guest_says(&uart, b"bye\n");
    drop(pipe);
    assert_eq!(one.line().unwrap(), "bye");
    assert_eq!(one.line(), None);
    guest_says(&uart, b"nobody listens");
}

/// As on a socket: a guest that never reads COM1, as Windows, must not have the places taken for good by
/// clients that typed and left. What the last of them typed still arrives once the guest does read.
#[test]
fn clients_that_left_make_room_and_their_words_still_arrive() {
    let (uart, name, pipe) = serve();
    for round in 0..3 * MAX_SERIAL_CLIENTS {
        let mut client = Client::connect(&name);
        client.say(&char::from(b'a' + round as u8).to_string().repeat(100));
        // The guest's own words do not cost a client that left what it typed.
        guest_says(&uart, b"!");
        drop(client);
    }
    wait_for(|| pipe.client_count() == MAX_SERIAL_CLIENTS && uart.rx_pending() == RX_CAP);

    let mut client = Client::connect(&name);
    guest_says(&uart, b"?");
    let mut read = Vec::new();
    wait_for(|| {
        while uart.rx_pending() > 0 {
            read.push(uart.pio_read(0, 1) as u8);
        }
        pipe.client_count() == 1
    });
    let last = b'a' + 3 * MAX_SERIAL_CLIENTS as u8 - 1;
    assert_eq!(read.iter().filter(|&&byte| byte == last).count(), 100);
    guest_says(&uart, b"here\n");
    assert!(client.line().unwrap().ends_with("here"));
}

#[test]
fn there_are_only_so_many_places() {
    let (uart, name, pipe) = serve();
    let mut clients: Vec<Client> = (0..MAX_SERIAL_CLIENTS).map(|_| Client::connect(&name)).collect();
    wait_for(|| pipe.client_count() == MAX_SERIAL_CLIENTS);
    // It is sent away, and the others stay.
    assert_eq!(Client::connect(&name).line(), None);
    guest_says(&uart, b"still here\n");
    for client in &mut clients {
        assert_eq!(client.line().unwrap(), "still here");
    }
    clients.pop();
    wait_for(|| pipe.client_count() == MAX_SERIAL_CLIENTS - 1);
    let mut next = Client::connect(&name);
    wait_for(|| pipe.client_count() == MAX_SERIAL_CLIENTS);
    guest_says(&uart, b"welcome\n");
    assert_eq!(next.line().unwrap(), "welcome");
}

#[test]
fn a_client_that_never_reads_holds_neither_the_guest_nor_the_others_up() {
    const LINE: usize = 100;
    // Far more than is kept for it.
    const LINES: usize = 4 * MAX_CLIENT_TX_BUF / LINE;
    let (uart, name, pipe) = serve();
    let (mut deaf, mut client) = (Client::connect(&name), Client::connect(&name));
    wait_for(|| pipe.client_count() == 2);
    // On a thread of its own, as a guest that is held up can't be ended.
    let guest = Arc::clone(&uart);
    let ((tell, told), (back, returned)) = (mpsc::channel(), mpsc::channel());
    thread::spawn(move || {
        for _ in 0..LINES {
            guest_says(&guest, &[&[b'x'; LINE - 2][..], b"\r\n"].concat());
            if tell.send(client.line()).is_err() {
                return;
            }
        }
        // For what is still to come.
        let _ = back.send(client);
    });
    for line in 0..LINES {
        let heard = told.recv_timeout(LIMIT).unwrap_or_else(|e| panic!("held up at line {line}: {e}"));
        assert_eq!(heard.unwrap().len(), LINE - 2);
    }
    let mut client = returned.recv_timeout(LIMIT).unwrap();
    // It gets the newest, once it does read.
    guest_says(&uart, b"the newest\n");
    let mut heard = 0;
    while !deaf.line().unwrap().ends_with("the newest") {
        heard += 1;
    }
    assert!((500..3 * MAX_CLIENT_TX_BUF / LINE).contains(&heard), "{heard}");
    assert_eq!(client.line().unwrap(), "the newest");
}

/// The machine's end may come at any moment of the thread's round, right after the guest's last words too.
#[test]
fn the_end_is_never_missed_and_the_last_words_never_lost() {
    const ROUNDS: u32 = 2000;
    let (tell, told) = mpsc::channel();
    // On a thread of its own, as one that waits for good can't be ended.
    thread::spawn(move || {
        for round in 0..ROUNDS {
            let (uart, name, pipe) = serve();
            let mut client = Client::connect(&name);
            wait_for(|| pipe.client_count() == 1);
            // The thread is in the middle of something, and each time of something else.
            if round % 2 == 0 {
                client.say("x");
            }
            guest_says(&uart, &b"and so on and on, bye\n"[round as usize % 18..]);
            let pause = Duration::from_nanos(u64::from(round) * 7919 % 20_000);
            let said = Instant::now();
            while said.elapsed() < pause {
                std::hint::spin_loop();
            }
            drop(pipe);
            let line = client.line();
            if tell.send(line).is_err() {
                return;
            }
        }
    });
    for round in 0..ROUNDS {
        let line = told.recv_timeout(LIMIT).unwrap_or_else(|e| panic!("round {round} has no end: {e}"));
        assert!(line.as_ref().is_some_and(|line| line.ends_with("bye")), "round {round}: {line:?}");
    }
}

/// Whoever is on the pipe hears all of it, and the log has none of it, whether anybody is there or not.
#[test]
fn the_answers_of_the_remote_views_channel_go_to_the_pipe_and_not_to_the_consoles_log() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("console.log");
    let uart = Arc::new(Com1Serial::new(Arc::new(NoLines), Some(&path)).unwrap());
    uart.leave_out_of_log("guesthouse: ctl ");
    let name = new_name();
    let pipe = uart.attach_pipe(serve_pipe(&name, SERIAL_PIPE_ENDS).unwrap()).unwrap();
    guest_says(&uart, b"guesthouse: ctl answer 1 0 1/1 abcd\nnobody is here\n");
    let mut client = Client::connect(&name);
    wait_for(|| pipe.client_count() == 1);
    guest_says(&uart, b"guesthouse: ctl answer 2 0 1/1 abcd\nsomebody is here\n");
    assert_eq!(client.line().unwrap(), "guesthouse: ctl answer 2 0 1/1 abcd");
    assert_eq!(client.line().unwrap(), "somebody is here");
    // It leaves in the middle of one.
    guest_says(&uart, b"guesthouse: ctl answer 3 0 ");
    drop(client);
    wait_for(|| pipe.client_count() == 0);
    guest_says(&uart, b"1/1 abcd\nnobody is here again\n");
    uart.flush();
    assert_eq!(std::fs::read(&path).unwrap(), b"nobody is here\nsomebody is here\nnobody is here again\n");
}
