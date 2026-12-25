//! A guest program's process: takes packets in, has a [`Program`] answer the messages, and passes on what that
//! asks of the VMM.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use guesthouse_messages::notice::Notice;

use crate::copier::wire::{Model, Order, Word};
use crate::driver::{Driver, Share};
use crate::goods::Goods;
use crate::guest::GuestMemory;
use crate::jailed::Jail;
use crate::kernel::{Graphics, Windows};
use crate::link::Link;
use crate::objects::lock;
use crate::picture::pages::View;
use crate::picture::{Copier, CopierSays, Said};
use crate::pipe::{self, FromProgram, Kernel, Shared, Sharing, Start, ToProgram};
use crate::program::{self, Asked, Card, Health, Program, Setup};
use crate::standin::Standin;
use crate::{Vendor, Which};

/// The first argument of the VMM where it is to be a guest program's process and nothing else.
pub const GPU_PROGRAM: &str = "gpu-program";

/// The first thing that a process says. A test program can't keep its harness from saying something before.
pub const HELLO: &[u8] = b"guesthouse-gpu-program: here\n";
/// How much there may be before it.
const MOST_NOISE: usize = 4096;
/// How soon the VMM hears that a program's work has failed.
const LOOK_EVERY: Duration = Duration::from_millis(250);

/// What [`run`] does first, with the jail that it finds itself in.
pub fn say_hello(to: &mut impl Write, jail: Jail) -> io::Result<()> {
    to.write_all(HELLO)?;
    pipe::send(to, &FromProgram::Jailed(jail).encode())
}

/// Reads until the process has said `hello`, that it's there.
pub fn wait_for_hello(from: &mut impl Read, hello: &[u8]) -> io::Result<()> {
    let mut heard = Vec::new();
    while !heard.ends_with(hello) {
        let mut byte = [0];
        from.read_exact(&mut byte)?;
        heard.push(byte[0]);
        if heard.len() > MOST_NOISE {
            return Err(io::Error::other("it doesn't talk as such a process does"));
        }
    }
    Ok(())
}

/// The same for a guest program's, which says next in what jail it is.
pub fn wait_for_jail(from: &mut impl Read) -> io::Result<Jail> {
    wait_for_hello(from, HELLO)?;
    match FromProgram::read(from)? {
        Some(FromProgram::Jailed(jail)) => Ok(jail),
        _ => Err(io::Error::other("it doesn't say what its jail is")),
    }
}

/// Is a guest program's process until the VMM closes the pipe. What goes wrong is in the VMM's log already.
pub fn run() -> io::Result<()> {
    let own = |handle: io::Result<OwnedHandle>| handle.map(File::from);
    let input = own(io::stdin().as_handle().try_clone_to_owned());
    let output = own(io::stdout().as_handle().try_clone_to_owned());
    let served = input.and_then(|input| serve(input, output?));
    served.inspect_err(|error| eprintln!("guesthouse-gpu-program: {error}"))
}

/// A question that the VMM hasn't answered yet.
type Waiting = HashMap<u64, Sender<Option<u64>>>;

/// The way to the VMM.
struct Output(Mutex<Box<dyn Write + Send>>);

impl Output {
    /// If the VMM is gone nobody misses this.
    fn send(&self, packet: &FromProgram) {
        let _ = pipe::send(&mut *lock(&self.0), &packet.encode());
    }
}

/// The VMM, as the program's threads see it.
struct Vmm {
    output: Arc<Output>,
    /// `None` once no more answers come.
    waiting: Mutex<Option<Waiting>>,
    next: AtomicU64,
    copier: Arc<ToCopier>,
}

/// The copier, as this process sees it: only through the VMM.
struct ToCopier {
    output: Arc<Output>,
    asked: Mutex<Copies>,
}

#[derive(Default)]
struct Copies {
    buffer: Option<Arc<View>>,
    waiting: HashMap<u64, CopierSays>,
}

impl ToCopier {
    fn send(&self, word: Word) {
        self.output.send(&FromProgram::Copier(word));
    }

    /// The VMM has something to say about them.
    fn heard(&self, word: Word) -> io::Result<()> {
        let mut asked = lock(&self.asked);
        let (number, said) = match word {
            Word::Buffer { handle, .. } => {
                asked.buffer = Some(Arc::new(View::to_read(own(handle).as_handle())?));
                return Ok(());
            }
            Word::Copied { number, made } => {
                let buffer = asked.buffer.clone().ok_or_else(|| io::Error::other("a copy to nowhere"))?;
                (number, Said::Copied(made, buffer))
            }
            Word::NotCopied { number, kind, why } => (number, Said::Not(kind, why)),
            Word::Modelled { number, data } => (number, Said::Model(data)),
            Word::Begun { number } => {
                if let Some(say) = asked.waiting.get_mut(&number) {
                    say(Said::Begun);
                }
                return Ok(());
            }
            _ => return Err(io::Error::other("a word about copies that isn't for here")),
        };
        let say = asked.waiting.remove(&number);
        drop(asked);
        if let Some(mut say) = say {
            say(said);
        }
        Ok(())
    }
}

impl Copier for ToCopier {
    fn prepare(&self) {
        self.send(Word::Prepare);
    }

    fn open(&self, surface: u64, handle: OwnedHandle) {
        // The VMM closes it here as it takes it.
        let handle = handle.into_raw_handle().expose_provenance() as u64;
        self.send(Word::Open { surface, handle });
    }

    fn forget(&self, surface: u64) {
        self.send(Word::Forget { surface });
    }

    fn copy(&self, order: Order, say: CopierSays) {
        lock(&self.asked).waiting.insert(order.number, say);
        self.send(Word::Copy(order));
    }

    fn model(&self, model: Model, say: CopierSays) {
        lock(&self.asked).waiting.insert(model.number, say);
        self.send(Word::Model(model));
    }
}

impl Vmm {
    fn send(&self, packet: &FromProgram) {
        self.output.send(packet);
    }

    fn ask(&self, packet: impl FnOnce(u64) -> FromProgram) -> Option<u64> {
        let number = self.next.fetch_add(1, Ordering::Relaxed);
        let (give, answer) = mpsc::channel();
        lock(&self.waiting).as_mut()?.insert(number, give);
        self.send(&packet(number));
        answer.recv().ok().flatten()
    }

    fn answered(&self, number: u64, at: Option<u64>) {
        let waiting = lock(&self.waiting).as_mut().and_then(|waiting| waiting.remove(&number));
        if let Some(waiting) = waiting {
            let _ = waiting.send(at);
        }
    }
}

impl Link for Vmm {
    fn show(&self, address: usize, bytes: u64, writable: bool) -> Option<u64> {
        self.ask(|number| FromProgram::Show { number, address: address as u64, bytes, writable })
    }

    /// The VMM closes the pipe only once the guest sees nothing of this process any more, so no answer is as
    /// good as one.
    fn hide(&self, at: u64) {
        self.ask(|number| FromProgram::Hide { number, at });
    }

    fn notice(&self, notice: Notice) {
        self.send(&FromProgram::Notice(notice));
    }

    fn rang(&self, object: u32) {
        self.send(&FromProgram::Rang(object));
    }

    fn let_go(&self, number: u32) {
        self.send(&FromProgram::LetGo(number));
    }

    fn unmade(&self, resource: u64) {
        self.send(&FromProgram::Unmade(resource));
    }

    fn take(&self, goods: Goods, amount: u64) -> Option<u64> {
        self.ask(|number| FromProgram::Take { number, goods, amount })
    }

    /// A VMM that is gone has nothing left.
    fn left(&self, goods: Goods) -> u64 {
        self.ask(|number| FromProgram::Left { number, goods }).unwrap_or(0)
    }

    fn give_back(&self, goods: Goods, amount: u64) {
        self.send(&FromProgram::GiveBack { goods, amount });
    }

    fn held(&self, record: &[u8]) {
        self.send(&FromProgram::Held(record.to_vec()));
    }

    fn work_failed(&self) {
        self.send(&FromProgram::WorkFailed);
    }

    fn gave_up(&self) {
        self.send(&FromProgram::GaveUp);
    }

    fn stuck(&self, why: &str) {
        self.send(&FromProgram::Stuck(why.into()));
    }

    fn tell(&self, bytes: &[u8]) {
        self.send(&FromProgram::Tell(bytes.to_vec()));
    }

    fn copier(&self) -> Option<Arc<dyn Copier>> {
        Some(Arc::clone(&self.copier) as _)
    }
}

/// A handle that the VMM has put in this process.
fn own(handle: u64) -> OwnedHandle {
    // SAFETY: the VMM made it for this process to own, and says its number once.
    unsafe { OwnedHandle::from_raw_handle(std::ptr::with_exposed_provenance_mut(handle as usize)) }
}

/// Which card it is, for the log.
pub(crate) fn about(card: &Card) -> String {
    let vendor = card.vendor;
    let place = card.place.map_or(String::new(), |place| format!(" at {place}"));
    let family = match (vendor, card.family) {
        (Vendor::Amd, 0) => ", of a family that isn't known".into(),
        (Vendor::Amd, family) => format!(", family {family}"),
        (Vendor::Nvidia, _) => String::new(),
    };
    let (name, engines, caution) = (vendor.name(), card.engines, vendor.caution());
    format!("{name} {:#06x}{place}{family}, {engines} engines{caution}", card.device)
}

fn ready(card: &Card) -> FromProgram {
    let (own, shared) = card.memory;
    FromProgram::Ready { card: about(card), own, shared }
}

fn serve(mut input: impl Read, mut output: impl Write + Send + 'static) -> io::Result<()> {
    say_hello(&mut output, Jail::of_this_process())?;
    let start = match ToProgram::read(&mut input)? {
        Some(ToProgram::Start(start)) => start,
        Some(ToProgram::Try(which)) => {
            let said = open(which).map_or_else(FromProgram::Failed, |(_, card)| ready(&card));
            return pipe::send(&mut output, &said.encode());
        }
        _ => return Err(io::Error::other("it wasn't told what to be")),
    };
    let Start { which, program, is_32_bit, limits, memory } = start;
    let output = Arc::new(Output(Mutex::new(Box::new(output))));
    let copier = ToCopier { output: Arc::clone(&output), asked: Mutex::default() };
    let vmm = Arc::new(Vmm {
        copier: Arc::new(copier),
        output,
        waiting: Mutex::new(Some(HashMap::new())),
        next: AtomicU64::new(1),
    });
    let guest = memory.map(|(section, spans)| GuestMemory::new(own(section), spans));
    let (driver, card) = match open(which) {
        Ok(opened) => opened,
        Err(why) => {
            vmm.send(&FromProgram::Failed(why));
            return Ok(());
        }
    };
    vmm.send(&ready(&card));
    let link = Arc::clone(&vmm) as Arc<dyn Link>;
    let setup = Setup { driver, card, program, is_32_bit, link, guest, limits };
    let (work, next) = mpsc::channel();
    let answering = Arc::clone(&vmm);
    // This thread goes on reading meanwhile: what the program shows is answered here.
    let worker = thread::Builder::new()
        .name("messages".into())
        .spawn(move || answer_messages(&answering, setup, &next))?;
    let read = take_in(&mut input, &vmm, &work);
    drop(work);
    *lock(&vmm.waiting) = None;
    let answered = worker.join().map_err(|_| io::Error::other(format!("{:#x} panicked", program.0)));
    read.and(answered)
}

pub(crate) fn open(which: Which) -> Result<(Driver, Card), String> {
    let Which { kernel, vendor, at } = which;
    let graphics: Arc<dyn Graphics> = match kernel {
        Kernel::Windows => Arc::new(Windows::load().map_err(|error| error.to_string())?),
        Kernel::StandIn => Arc::new(Standin::asked_for(vendor, at)),
    };
    let driver = Driver::new(graphics);
    let card = Card::find(&driver, vendor, at)?;
    Ok((driver, card))
}

fn take_in(input: &mut impl Read, vmm: &Vmm, work: &Sender<ToProgram>) -> io::Result<()> {
    while let Some(packet) = ToProgram::read(input)? {
        match packet {
            ToProgram::Shown { number, at } => vmm.answered(number, at),
            ToProgram::Hidden { number } => vmm.answered(number, Some(0)),
            ToProgram::Taken { number, amount } => vmm.answered(number, amount),
            ToProgram::Copier(word) => vmm.copier.heard(word)?,
            packet @ ToProgram::Message { .. } => {
                if work.send(packet).is_err() {
                    // The other thread has panicked, which is said once this one is through.
                    break;
                }
            }
            ToProgram::Start(_) | ToProgram::Try(_) => return Err(io::Error::other("it was started twice")),
        }
    }
    Ok(())
}

/// Looks after the program's devices until the other end of `over` is gone.
fn look_after(health: &Health, over: &Receiver<()>) {
    while over.recv_timeout(LOOK_EVERY) == Err(RecvTimeoutError::Timeout) && health.look() {}
}

fn answer_messages(vmm: &Arc<Vmm>, setup: Setup, next: &Receiver<ToProgram>) {
    let mut program = Program::new(setup, crate::picture::start);
    let (_until_the_end, over) = mpsc::channel();
    let health = program.health();
    let looks = thread::Builder::new().name("health".into()).spawn(move || look_after(&health, &over));
    if let Err(e) = looks {
        // The VMM still sees each reset of the card.
        eprintln!("guesthouse-gpu-program: nobody looks after its devices: {e}");
    }
    for packet in next {
        let ToProgram::Message { number, linux, share_by, given, bytes } = packet else { continue };
        let given = given.map(|Shared { handle, kind }| Share { handle: own(handle), kind });
        let vmm = Arc::clone(vmm);
        let asked = Asked { message: &bytes, linux, number: share_by, given: given.as_ref() };
        program.answer(&asked, move |answered| {
            let sharing = match answered.sharing {
                program::Sharing::None => Sharing::None,
                program::Sharing::Opened => Sharing::Opened,
                // The VMM closes it here as it takes it.
                program::Sharing::Offered(Share { handle, kind }, behind) => {
                    let number = handle.as_raw_handle().expose_provenance() as u64;
                    std::mem::forget(handle);
                    Sharing::Offered(Shared { handle: number, kind }, behind)
                }
            };
            vmm.send(&FromProgram::Answer { number, sharing, bytes: answered.bytes });
        });
    }
}

#[cfg(test)]
mod tests;
