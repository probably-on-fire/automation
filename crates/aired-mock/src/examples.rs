//! The example files the mock answers from (`aired/api-examples/`), built into the program so
//! that it runs alone. Only the files the mock reads are built in; the tests read the folder
//! itself and compare the mock's answers with it.

use serde_json::Value;

macro_rules! example {
    ($name:literal) => {
        ($name, include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../api-examples/", $name, ".json")))
    };
}

/// (name, text) of every built-in example.
const FILES: &[(&str, &str)] = &[
    example!("status.on-air"),
    example!("log.get"),
    example!("log.get.v2"),
    example!("stations.list"),
    example!("scenario.silent"),
    example!("scenario.silent.as-built"),
    example!("scenario.engines-stopped"),
    example!("scenario.engines-stopped.as-built"),
    example!("scenario.connection-dropped"),
    example!("scenario.slow"),
];

/// The example `name` (without `.json`), parsed. The files are built in and checked by the
/// tests, so a missing or broken one is a fault of the build, not of the user.
pub fn get(name: &str) -> Value {
    let text = FILES.iter().find(|(n, _)| *n == name).map(|(_, t)| *t).unwrap_or("null");
    serde_json::from_str(text).unwrap_or(Value::Null)
}

/// The names of the built-in examples.
pub fn names() -> impl Iterator<Item = &'static str> {
    FILES.iter().map(|(n, _)| *n)
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_built_in_example_parses_and_names_itself() {
        for name in super::names() {
            let v = super::get(name);
            assert_eq!(v["example"], name, "{name}");
        }
    }
}
