//! `watch` runs for months: it never prints with the std print macros, which panic when stdout
//! or stderr is a closed pipe and would silently stop the library. It writes through the shared
//! aired-proc logger instead. (The one-shot commands may print.)

use std::fs;
use std::path::Path;

const MACROS: [&str; 5] = ["println!", "print!", "eprintln!", "eprint!", "dbg!"];

fn assert_no_print(what: &str, code: &str) {
    for (n, line) in code.lines().enumerate() {
        for mac in MACROS {
            let found = line.match_indices(mac).any(|(i, _)| {
                // `writeln!` is fine; `eprintln!` also contains `println!`, which is also banned.
                !line[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_') || mac.starts_with('e')
            });
            assert!(!found, "{what}:{}: `{mac}` on the watch path: {line}", n + 1);
        }
    }
}

#[test]
fn watch_path_has_no_panicking_print_macros() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    // The scanner and the index, which watch runs, outside their tests.
    for file in ["lib.rs", "scan.rs", "index.rs", "store.rs"] {
        let text = fs::read_to_string(src.join(file)).unwrap();
        assert_no_print(file, text.split("#[cfg(test)]").next().unwrap());
    }
    // The watch command itself: from `fn cmd_watch` to the next command.
    let main = fs::read_to_string(src.join("main.rs")).unwrap();
    let start = main.find("fn cmd_watch").expect("cmd_watch");
    let end = start + main[start..].find("fn describe").expect("the function after watch_loop");
    let watch = &main[start..end];
    assert!(watch.contains("fn watch_loop") && watch.contains("aired_proc::say"), "{watch}");
    assert_no_print("main.rs (watch)", watch);
}
