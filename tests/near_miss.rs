//! Run with cargo test --release --test near_miss -- --ignored --nocapture.
//! Timings include each preview running to completion and accepting the search.
//! The longest key excludes time spent resuming a paused search.

use std::time::Instant;

use mmte::document::Document;
use mmte::editor::Editor;
use ropey::Rope;

#[test]
#[ignore = "large editor search benchmark"]
fn near_misses() {
    let row = format!(
        "example_function_input 2026 DEBUG xyzabcdefghi abcdefghijklmnopqrstuvwxyz aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa {}\n",
        "-".repeat(144)
    );
    println!("MB round case total_us longest_key_us pauses");
    for (mb, rounds) in [(10, 5), (100, 3), (500, 1)] {
        let text = Rope::from_str(&row.repeat(mb * 1_000_000 / row.len()));
        for round in 0..rounds {
            for (case, query) in [
                ("prefix", "example_function_inpus"),
                ("suffix", "exbmple_function_input"),
                ("middle", "example_functian_input"),
                ("repeat", "aaaaaaaaaaaaaaaaaaaab"),
                ("exact", "example_function_inpus"),
                ("regex", "example_function.*ERROR"),
                ("control", "unrelated"),
                ("hit", "example_function_input"),
                ("reverse-prefix", "example_function_inpus"),
                ("reverse-middle", "example_functian_input"),
                ("reverse-regex", "example_function.*ERROR"),
                ("reverse-control", "unrelated"),
            ] {
                let mut ed = Editor::new(Document::empty());
                ed.doc.text = text.clone();
                ed.regs.use_clipboard = false;
                ed.opts.ignorecase = case != "exact";
                ed.set_waiting(Default::default());
                let direction = if case.starts_with("reverse-") {
                    ed.type_keys("G");
                    '?'
                } else {
                    '/'
                };
                let expected = ed.line() + usize::from(case == "hit");
                let mut pauses = 0;
                let mut longest = 0;
                let start = Instant::now();
                for key in format!("{direction}{query}").chars() {
                    let key_start = Instant::now();
                    ed.type_keys(&key.to_string());
                    longest = longest.max(key_start.elapsed().as_micros());
                    while ed.search_paused() {
                        ed.on_timeout();
                        pauses += 1;
                    }
                }
                ed.type_keys("<CR>");
                let total = start.elapsed().as_micros();
                assert_eq!(ed.line(), expected, "{case}");
                println!("{mb} {round} {case} {total} {longest} {pauses}");
            }
        }
    }
}
