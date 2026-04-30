//! A stand-in debug adapter for the tests. Its argument says how it behaves.
//! `program` is the program it "debugs", which just runs for a while.

use std::io::{Read, Write};
use std::process::{Child, Command, exit};
use std::time::Duration;

use serde_json::{Value, json};

fn send(msg: Value) {
    let body = msg.to_string();
    print!("Content-Length: {}\r\n\r\n{body}", body.len());
    std::io::stdout().flush().unwrap();
}

fn event(name: &str, body: Value) {
    send(json!({"type": "event", "event": name, "body": body}));
}

fn read() -> Option<Value> {
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        std::io::stdin().read_exact(&mut byte).ok()?;
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).unwrap();
    let len = head.trim().strip_prefix("Content-Length: ").unwrap().parse().unwrap();
    let mut body = vec![0; len];
    std::io::stdin().read_exact(&mut body).ok()?;
    Some(serde_json::from_slice(&body).unwrap())
}

fn main() {
    let how = std::env::args().nth(1).unwrap_or_default();
    if how == "program" {
        std::thread::sleep(Duration::from_secs(20));
        return;
    }
    let mut program: Option<Child> = None;
    // Where the "program" is, and its breakpoints: lines from 1.
    let (mut path, mut lines, mut at) = (String::new(), Vec::<i64>::new(), 0);
    let stopped = |reason: &str| event("stopped", json!({"reason": reason, "threadId": 5}));
    let over = || {
        event("exited", json!({"exitCode": 3}));
        event("terminated", Value::Null);
    };
    while let Some(msg) = read() {
        if msg["type"] == "response" {
            // The answer to what this asked, for the test to see.
            event("answered", json!({"success": msg["success"], "to": msg["request_seq"]}));
            continue;
        }
        let command = msg["command"].as_str().unwrap();
        let reply = |body: Value| {
            send(
                json!({"type": "response", "request_seq": msg["seq"], "command": command,
                        "success": true, "body": body}),
            );
        };
        match command {
            "initialize" if how == "refuse" => send(json!({"type": "response", "request_seq": msg["seq"],
                "command": command, "success": false, "message": "not today"})),
            "initialize" if how == "quit" => exit(1),
            "initialize" => {
                assert_eq!(msg["arguments"]["linesStartAt1"], true);
                if how == "noise" {
                    print!("warming up\n\nContent-Length: 3\r\n\r\n???");
                    send(json!({"type": "response", "request_seq": 99, "command": "initialize", "success": true}));
                }
                let more = how != "plain";
                reply(
                    json!({"supportsConditionalBreakpoints": more, "supportsEvaluateForHovers": more,
                        "supportsConfigurationDoneRequest": true}),
                );
            }
            "launch" if msg["arguments"]["args"][0] == "bad" => send(json!({"type": "response",
                "request_seq": msg["seq"], "command": command, "success": false, "message": "can't run that"})),
            "launch" if how == "terminal" => {
                let me = std::env::current_exe().unwrap();
                send(
                    json!({"type": "request", "seq": 7, "command": "runInTerminal", "arguments": {
                    "args": [me, "program"], "cwd": "/", "env": {"ONE": "1", "TWO": null}}}),
                );
                let answer = read().unwrap();
                assert_eq!(
                    (&answer["request_seq"], &answer["command"]),
                    (&json!(7), &json!("runInTerminal"))
                );
                if answer["success"] == false {
                    send(
                        json!({"type": "response", "request_seq": msg["seq"], "command": command,
                        "success": false, "message": answer["message"]}),
                    );
                    continue;
                }
                event("answered", answer["body"].clone());
                event("initialized", Value::Null);
                reply(Value::Null);
            }
            "launch" => {
                let me = std::env::current_exe().unwrap();
                let child = Command::new(me).arg("program").spawn().unwrap();
                event(
                    "process",
                    json!({"startMethod": "launch", "systemProcessId": child.id()}),
                );
                program = Some(child);
                event(
                    "output",
                    json!({"category": "stdout", "output": format!("args {}\n", msg["arguments"]["args"])}),
                );
                event("initialized", Value::Null);
                reply(Value::Null);
                match how.as_str() {
                    "crash" => exit(1),
                    "hang" => std::thread::sleep(Duration::from_secs(20)),
                    "ask" => send(json!({"type": "request", "seq": 7, "command": "startDebugging"})),
                    _ => {}
                }
            }
            // There is no code on line 1, and line 2's is on line 3.
            "setBreakpoints" => {
                path = msg["arguments"]["source"]["path"].as_str().unwrap().to_string();
                let asked = msg["arguments"]["breakpoints"].as_array().unwrap();
                // A condition is never true, or `bad`.
                let stops = asked.iter().filter(|b| b["condition"].is_null() || how == "plain");
                lines = stops.map(|b| b["line"].as_i64().unwrap()).collect();
                let placed = asked.iter().map(|b| {
                    let l = b["line"].as_i64().unwrap();
                    match b["condition"] == "bad" {
                        true => json!({"id": l, "verified": false, "message": "can't read that"}),
                        false => json!({"id": l, "verified": l != 1, "line": if l == 2 { 3 } else { l }}),
                    }
                });
                let placed: Vec<Value> = placed.collect();
                reply(json!({"breakpoints": placed}));
            }
            "configurationDone" | "continue" => {
                reply(Value::Null);
                // While the program loads, its breakpoints have no place for a moment.
                if how == "doubt" {
                    for l in &lines {
                        let b = json!({"id": l, "verified": false, "line": l});
                        event("breakpoint", json!({"reason": "changed", "breakpoint": b}));
                    }
                }
                match lines
                    .iter()
                    .map(|l| if *l == 2 { 3 } else { *l })
                    .filter(|l| *l > at.max(1))
                    .min()
                {
                    Some(line) => {
                        at = line;
                        stopped("breakpoint");
                    }
                    None if how == "run on" => {}
                    None => over(),
                }
            }
            "next" | "stepIn" | "stepOut" if at == 5 => send(json!({"type": "response", "request_seq": msg["seq"],
                "command": command, "success": false, "message": "can't step here"})),
            "next" | "stepIn" | "stepOut" => {
                assert_eq!(msg["arguments"]["threadId"], 5);
                reply(Value::Null);
                at += 1;
                stopped("step");
            }
            "threads" => reply(json!({"threads": [{"id": 5, "name": "main"}]})),
            "pause" => {
                reply(Value::Null);
                stopped("pause");
            }
            "stackTrace" => reply(json!({"stackFrames": [
                {"id": 1, "name": "inner", "line": 9, "column": 1, "source": {"path": "/no/such/file"}},
                {"id": 2, "name": "main", "line": at, "column": 1, "source": {"path": path}},
            ]})),
            "scopes" => {
                // The variables of `inner` can't be read, and the others are `main`'s.
                if msg["arguments"]["frameId"] == 1 {
                    send(json!({"type": "response", "request_seq": msg["seq"],
                        "command": command, "success": false, "message": "no such function"}));
                    continue;
                }
                assert_eq!(msg["arguments"]["frameId"], 2);
                reply(json!({"scopes": [
                    {"name": "Registers", "presentationHint": "registers", "variablesReference": 1},
                    {"name": "Locals", "presentationHint": "locals", "variablesReference": 2},
                ]}));
            }
            "variables" => reply(match msg["arguments"]["variablesReference"].as_i64() {
                Some(2) => json!({"variables": [
                    {"name": "n", "value": at.to_string(), "variablesReference": 0},
                    {"name": "p", "value": "Point", "variablesReference": 7},
                ]}),
                Some(7) => json!({"variables": [
                    {"name": "x", "value": "1", "variablesReference": 0},
                    {"name": "y", "value": "2", "variablesReference": 8},
                ]}),
                Some(8) => json!({"variables": [{"name": "deep", "value": "3", "variablesReference": 0}]}),
                other => panic!("{other:?}"),
            }),
            "evaluate" => {
                let asked = &msg["arguments"];
                assert_eq!(asked["frameId"], 2);
                assert!(asked["context"] == "hover" || asked["context"] == "watch");
                match asked["expression"].as_str().unwrap() {
                    "n" => reply(json!({"result": at.to_string(), "variablesReference": 0})),
                    "p" => reply(json!({"result": "Point", "variablesReference": 7})),
                    "p.x" => reply(json!({"result": "1", "variablesReference": 0})),
                    _ => send(
                        json!({"type": "response", "request_seq": msg["seq"], "command": command,
                        "success": false, "message": "no such variable"}),
                    ),
                }
            }
            "disconnect" => {
                assert_eq!(msg["arguments"]["terminateDebuggee"], true);
                if let Some(mut p) = program.take() {
                    p.kill().unwrap();
                    p.wait().unwrap();
                }
                reply(Value::Null);
                if how == "linger" {
                    std::thread::sleep(Duration::from_secs(20));
                }
                return;
            }
            "fail" => send(
                json!({"type": "response", "request_seq": msg["seq"], "command": command,
                                  "success": false, "message": "no such thing"}),
            ),
            _ => reply(msg["arguments"].clone()),
        }
    }
    // bvm is gone without a goodbye.
    if let Some(mut p) = program {
        p.kill().unwrap();
        p.wait().unwrap();
    }
}
