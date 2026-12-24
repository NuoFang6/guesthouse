//! A machine deleted while another request for it is being answered: that request is told there is no
//! such machine, and nothing else comes of it.

use super::places::refused_with;
use super::*;

/// A window whose user's share is checked for so long that the machine `win` is deleted meanwhile.
struct DeletesMeanwhile {
    service: Arc<Service<Pretend>>,
    answers: Sender<Answer>,
}

impl Connection for DeletesMeanwhile {
    fn send(&mut self, answer: &Answer) -> io::Result<()> {
        self.answers.send(answer.clone()).map_err(io::Error::other)
    }

    fn gone(&mut self) -> bool {
        false
    }

    fn may_read(&mut self, _: &Path) -> Result<(PathBuf, Held), String> {
        unreachable!()
    }

    fn may_share(&mut self, _: &Path, _: bool) -> Result<Held, String> {
        assert_eq!(ask(&self.service, Request::Delete { name: "win".into() }), [Answer::Ok]);
        Ok(Box::new(()))
    }

    fn may_place(&mut self, _: &Path) -> Result<Held, String> {
        unreachable!()
    }

    fn asker(&self) -> Asker {
        Asker { user: USER.into(), administrator: false }
    }
}

#[test]
fn a_change_whose_machine_is_deleted_while_its_share_is_checked_says_there_is_none() {
    let setup = setup("deleted-change", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    let folder = setup.root.join("shared");
    fs::create_dir_all(&folder).unwrap();
    let shares = vec![Share { folder, read_only: false }];
    let settings = MachineSettings { shares, ..hardware(8192, Card::Default) };
    let (answers, received) = channel();
    let request = Request::Change { name: "win".into(), settings };
    service.answer(request, &mut DeletesMeanwhile { service: Arc::clone(service), answers });
    let answers: Vec<Answer> = received.try_iter().collect();
    assert_eq!(refused_with(&answers), "There is no machine called win.");
    assert!(!service.machines().store.folder("win").exists(), "its settings aren't written again");
}

#[test]
fn work_in_the_background_isnt_begun_on_a_machine_that_is_gone() {
    let setup = setup("deleted-background", Pretend::default());
    let answer =
        setup.service.in_background("win", "Working".into(), |_, _| panic!("there is nothing to work on"));
    assert_eq!(refused_with(&[answer]), "There is no machine called win.");
}

/// Each request finds its machine and then looks at it again, and a machine may go in between. Here one
/// goes and comes back all the while the requests are asked, many times each, and each is answered.
#[test]
fn every_request_is_answered_while_its_machine_comes_and_goes() {
    const TIMES: usize = 400;
    let setup = setup("comes-and-goes", Pretend::default());
    let service = &setup.service;
    ask(service, Request::Create { machine: new_machine(&setup, "win") });
    let disk = service.machines().store.disk("win");
    let record = Record { installed: true, screen: Some("aa".into()), ..Record::load(&disk).unwrap() };
    record.save(&disk).unwrap();
    let settings = service.machines().lock()["win"].settings.clone();
    // A start gets as far as it does while Hyper-V is being turned on, so none runs.
    service.turning.lock().unwrap().on = Some((WindowsFeature::HyperV, None));

    let name = || "win".to_owned();
    let share = |on, pairing| Request::Share { name: name(), on, pairing, pairing_seconds: None };
    let requests = [
        Request::Start { name: name() },
        Request::Stop { name: name() },
        Request::End { name: name() },
        Request::Screen { name: name() },
        Request::RemoteDesktop { name: name() },
        Request::View { name: name() },
        Request::McpScreen { name: name() },
        Request::RemoteView { name: name() },
        share(Some(true), None),
        share(Some(false), None),
        share(None, Some(true)),
        Request::Change { name: name(), settings: hardware(8192, Card::Default) },
        Request::Grow { name: name(), size_gb: 128 },
        // Into the folder its disks are in, which is refused once the machine has been looked at.
        Request::Move { name: name(), folder: PathBuf::new() },
        // By a name that none can have, refused after the same look.
        Request::Duplicate { name: name(), copy: Some(String::new()), folder: None },
        // The first takes its files with it, and the others are refused for that.
        Request::Delete { name: name() },
    ];
    let over = AtomicBool::new(false);
    let failed: Vec<String> = thread::scope(|scope| {
        scope.spawn(|| {
            while !over.load(Ordering::SeqCst) {
                let mut entries = service.machines().lock();
                match entries.get("win").map(Entry::idle) {
                    Some(true) => drop(entries.remove("win")),
                    Some(false) => {}
                    None => drop(entries.insert(name(), Entry::new(settings.clone(), State::Off))),
                }
            }
        });
        let asked = requests.iter().filter(|request| {
            let each = || (0..TIMES).for_each(|_| assert_eq!(ask(service, (*request).clone()).len(), 1));
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(each)).is_err()
        });
        let failed = asked.map(|request| format!("{request:?}")).collect();
        over.store(true, Ordering::SeqCst);
        failed
    });
    assert_eq!(failed, [""; 0], "these weren't answered");
}
