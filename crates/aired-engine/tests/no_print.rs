//! The engine never prints with the std print macros outside tests: they panic when stdout or
//! stderr is a closed pipe, and a broken log channel must not take the station off the air.

use std::fs;
use std::path::Path;

#[test]
fn no_panicking_print_macros_outside_tests() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut checked = 0;
    for entry in fs::read_dir(&src).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        // Test modules sit at the end of a file.
        let code = text.split("#[cfg(test)]").next().unwrap();
        for (n, line) in code.lines().enumerate() {
            for mac in ["println!", "print!", "eprintln!", "eprint!", "dbg!"] {
                let found = line.match_indices(mac).any(|(i, _)| {
                    // `writeln!` is fine; `eprintln!` also contains `println!`, which is also banned.
                    !line[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_')
                        || mac.starts_with('e')
                });
                assert!(!found, "{}:{}: `{mac}` outside tests: {line}", path.display(), n + 1);
            }
        }
        checked += 1;
    }
    assert!(checked >= 3, "only {checked} source files checked");
}
