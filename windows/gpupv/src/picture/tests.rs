use std::sync::mpsc::channel;

use super::*;

#[test]
fn a_reply_is_given_once_and_from_any_thread() {
    let (given, answers) = channel();
    let reply = Reply::new(move |answer| given.send(answer).unwrap());
    std::thread::spawn(move || reply.send(Status::SUCCESS)).join().unwrap();
    assert_eq!(answers.iter().collect::<Vec<_>>(), [Some(Status::SUCCESS)]);
}

#[test]
fn a_reply_that_is_dropped_still_answers() {
    let (given, answers) = channel();
    drop(Reply::<Status>::new(move |answer| given.send(answer).unwrap()));
    assert_eq!(answers.iter().collect::<Vec<_>>(), [None]);
}

#[test]
fn an_allocation_lives_as_long_as_somebody_holds_it() {
    let allocation = Arc::new(());
    let surface = Surface {
        private_data: Arc::new([1, 2]),
        resource_data: Arc::new([]),
        runtime_data: Arc::new([]),
        bytes: 4096,
        primary: true,
        rows: None,
        is_shareable: false,
        backing: Backing::Host { resource: 1, allocation: 2 },
    };
    let held = Held::new(surface, allocation.clone());
    let another = held.clone();
    drop(held);
    assert_eq!((Arc::strong_count(&allocation), another.bytes), (2, 4096));
    drop(another);
    assert_eq!(Arc::strong_count(&allocation), 1);
}
