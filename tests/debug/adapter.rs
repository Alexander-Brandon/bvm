//! The connection against a stand-in adapter ([`crate::stand_in`]), run as a real
//! process over pipes.

use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use mmte::plugins::debug::adapter::{Adapter, Event, Incoming};
use serde_json::{Value, json};

use crate::stand_in;

fn start(how: &str) -> (Adapter, Receiver<Incoming>) {
    let (tx, rx) = mpsc::channel();
    let (command, args) = stand_in::command(how);
    let adapter = Adapter::start(&command, &args, Path::new("."), None, move |m| drop(tx.send(m)));
    (adapter.unwrap(), rx)
}

fn next(a: &mut Adapter, rx: &Receiver<Incoming>) -> Event {
    loop {
        let msg = rx.recv_timeout(Duration::from_secs(10)).expect("a message");
        if let Some(e) = a.receive(msg).pop() {
            return e;
        }
    }
}

fn runs(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process is there.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn is_gone(pid: i32) -> bool {
    let until = Instant::now() + Duration::from_secs(5);
    while runs(pid) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    !runs(pid)
}

/// Launches the program, and returns its process.
fn launch(a: &mut Adapter, rx: &Receiver<Incoming>) -> i32 {
    a.request("launch", json!({}));
    assert_eq!(next(a, rx), Event::Ready);
    let Event::Happened { name, body } = next(a, rx) else {
        panic!()
    };
    assert_eq!(name, "process");
    let pid = body["systemProcessId"].as_i64().unwrap() as i32;
    assert!(runs(pid));
    assert!(matches!(next(a, rx), Event::Happened { name, .. } if name == "output"));
    assert_eq!(next(a, rx), Event::Configure);
    assert!(matches!(next(a, rx), Event::Reply { result: Ok(_), .. }));
    pid
}

#[test]
fn a_whole_session() {
    let (mut a, rx) = start("normal");
    assert!(!a.can("supportsConditionalBreakpoints"));
    // Asked for before it is ready, so sent after.
    let pid = launch(&mut a, &rx);
    assert!(a.can("supportsConditionalBreakpoints") && !a.can("supportsStepBack"));
    let first = a.request("echo", json!({"text": "wide 界"}));
    let second = a.request("fail", Value::Null);
    let reply = |seq, command: &str, result| Event::Reply {
        seq,
        command: command.into(),
        result,
    };
    assert_eq!(next(&mut a, &rx), reply(first, "echo", Ok(json!({"text": "wide 界"}))));
    assert_eq!(next(&mut a, &rx), reply(second, "fail", Err("no such thing".into())));
    a.stop();
    a.stop();
    assert_eq!(next(&mut a, &rx), Event::Ended { error: None });
    assert!(is_gone(pid));
}

#[test]
fn an_adapter_that_stays_after_the_goodbye() {
    let (mut a, rx) = start("linger");
    let pid = launch(&mut a, &rx);
    let began = Instant::now();
    a.stop();
    assert_eq!(next(&mut a, &rx), Event::Ended { error: None });
    drop(a);
    assert!(is_gone(pid));
    assert!(began.elapsed() < Duration::from_secs(1));
}

#[test]
fn dropping_it_ends_the_program() {
    let (mut a, rx) = start("normal");
    let pid = launch(&mut a, &rx);
    let began = Instant::now();
    drop(a);
    assert!(is_gone(pid));
    assert!(began.elapsed() < Duration::from_secs(1), "without having to kill it");
}

#[test]
fn an_adapter_that_hangs_is_killed_with_its_program() {
    let (mut a, rx) = start("hang");
    let pid = launch(&mut a, &rx);
    let began = Instant::now();
    drop(a);
    assert!(is_gone(pid));
    assert!(began.elapsed() < Duration::from_secs(5));
}

#[test]
fn an_adapter_that_crashes_leaves_nothing_running() {
    let (mut a, rx) = start("crash");
    let pid = launch(&mut a, &rx);
    let Event::Ended { error: Some(e) } = next(&mut a, &rx) else {
        panic!()
    };
    assert_eq!(e, format!("{} ended unexpectedly", stand_in::name()));
    assert!(is_gone(pid));
}

#[test]
fn an_adapter_that_does_not_start() {
    let ended = |text: &str| Event::Ended {
        error: Some(format!("{} {text}", stand_in::name())),
    };
    let (mut a, rx) = start("refuse");
    assert_eq!(next(&mut a, &rx), ended("didn't start: not today"));
    let (mut a, rx) = start("quit");
    assert_eq!(next(&mut a, &rx), ended("ended before it was ready"));
    let missing = Adapter::start("no-such-adapter", &[], Path::new("."), None, |_| {});
    assert_eq!(missing.err().unwrap(), "no-such-adapter: not found");
}

#[test]
fn noise_is_skipped_and_requests_are_answered() {
    let (mut a, rx) = start("noise");
    assert_eq!(next(&mut a, &rx), Event::Ready);
    let (mut a, rx) = start("ask");
    launch(&mut a, &rx);
    let answered = json!({"success": false, "to": 7});
    assert_eq!(
        next(&mut a, &rx),
        Event::Happened {
            name: "answered".into(),
            body: answered
        }
    );
}

#[test]
fn a_program_in_a_terminal() {
    let start = || {
        let (mut a, rx) = start("terminal");
        a.request("launch", json!({}));
        assert_eq!(next(&mut a, &rx), Event::Ready);
        let Event::Terminal {
            request,
            args,
            dir,
            env,
        } = next(&mut a, &rx)
        else {
            panic!()
        };
        assert_eq!(
            (args.last().unwrap().as_str(), dir.as_path()),
            ("program", Path::new("/"))
        );
        assert_eq!(env, [("ONE".into(), Some("1".into())), ("TWO".into(), None)]);
        (a, rx, request, args)
    };
    let (mut a, rx, request, args) = start();
    let mut program = std::process::Command::new(&args[0]).args(&args[1..]).spawn().unwrap();
    a.ran(request, Ok(program.id()));
    let body = json!({ "processId": program.id() });
    let answered = Event::Happened {
        name: "answered".into(),
        body,
    };
    assert_eq!(next(&mut a, &rx), answered);
    // It isn't the adapter's child, and is ended with it all the same.
    drop(a);
    assert!(!program.wait().unwrap().success());

    let (mut a, rx, request, _) = start();
    a.ran(request, Err("no room".into()));
    let Event::Reply { result, .. } = next(&mut a, &rx) else {
        panic!()
    };
    assert_eq!(result, Err("no room".into()));
}

#[test]
fn messages_from_an_older_adapter_are_ignored() {
    let (mut old, old_rx) = start("normal");
    let (mut new, new_rx) = start("normal");
    let late = old_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(new.receive(late).is_empty());
    assert_eq!(next(&mut new, &new_rx), Event::Ready);
    old.stop();
}
