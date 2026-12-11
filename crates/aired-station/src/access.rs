//! Who is asking, and how much a command may change: the two keys of the control API (the
//! person's and the assistant's), the [`Principal`] each one stands for, and the [`Level`] of
//! every command. What the assistant may do with each level, the station's switch and the
//! requests that wait for a person are track A's ([`AccessShared`] is the place for them).

use crate::commands::Command;
use crate::settings::Settings;
use serde_json::Value;
use std::io;
use std::path::{Path, PathBuf};

/// Who a request with a valid key comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Principal {
    /// The person's key (the status page, the command line, a script): today's only key.
    Operator,
    /// The assistant's key (an LLM, through `aired-mcp`).
    Assistant,
}

impl Principal {
    /// `operator` or `assistant`, as the audit spells it.
    pub fn name(self) -> &'static str {
        match self {
            Principal::Operator => "operator",
            Principal::Assistant => "assistant",
        }
    }
}

/// How much a command changes, from least to most.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Changes nothing.
    Read,
    /// Changes what has not aired yet (the log).
    Plan,
    /// Changes what is on air now.
    OnAir,
    /// Only a person may do it (it can make a station silent).
    Person,
}

/// The level of `c`. A match with no catch-all arm: a new command does not build until it has
/// a level.
pub fn level_of(c: &Command) -> Level {
    match c {
        Command::ReloadLog { .. } => Level::Plan,
        Command::Skip | Command::SkipItem { .. } | Command::PlayNow { .. } | Command::Resume => Level::OnAir,
        Command::Stop => Level::Person,
    }
}

/// The person's key, in the keys folder.
pub const OPERATOR_KEY_FILE: &str = "operator.key";
/// The assistant's key, in the keys folder.
pub const ASSISTANT_KEY_FILE: &str = "assistant.key";

/// The keys the control API knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keys {
    /// [`Principal::Operator`].
    pub operator: String,
    /// [`Principal::Assistant`] (None: no keys folder, so there is no assistant's key).
    pub assistant: Option<String>,
}

impl Keys {
    /// The one key of a setup without a keys folder: the person's.
    pub fn operator_only(operator: String) -> Keys {
        Keys { operator, assistant: None }
    }
}

/// The keys as the settings say: with `keys_dir`, `operator.key` and `assistant.key` in it;
/// without, today's single key in `<runtime dir>/api-token`, the person's. A key file that is
/// missing, does not hold a key, or (on Unix) others can read is replaced by a new key: 32
/// random bytes in hex, readable by its user only.
pub fn load_or_create_keys(settings: &Settings) -> io::Result<Keys> {
    match &settings.keys_dir {
        None => crate::api::load_or_create_token(&settings.runtime_dir).map(Keys::operator_only),
        Some(dir) => Ok(Keys {
            operator: crate::api::load_or_create_key(dir, OPERATOR_KEY_FILE)?,
            assistant: Some(crate::api::load_or_create_key(dir, ASSISTANT_KEY_FILE)?),
        }),
    }
}

/// One station's access state: the switch that lets the assistant ask for on-air changes, and
/// the requests waiting for a person. A stub until track A fills it in: the switch is off and
/// nothing waits.
#[derive(Debug)]
pub struct AccessShared {
    state_dir: PathBuf,
}

impl AccessShared {
    /// For the station whose state folder is `state_dir`.
    pub fn new(state_dir: &Path) -> AccessShared {
        AccessShared { state_dir: state_dir.to_path_buf() }
    }

    /// The station's state folder.
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Whether the assistant may ask for on-air changes on this station (each still allowed
    /// by a person).
    pub fn assistant_on_air(&self) -> bool {
        false
    }

    /// The requests waiting for a person, as the status shows them.
    pub fn waiting(&self) -> Vec<Value> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    #[test]
    fn level_of_every_command() {
        let d = date!(2026 - 12 - 11);
        assert_eq!(level_of(&Command::ReloadLog { date: None }), Level::Plan);
        assert_eq!(level_of(&Command::ReloadLog { date: Some(d) }), Level::Plan);
        assert_eq!(level_of(&Command::Skip), Level::OnAir);
        assert_eq!(level_of(&Command::SkipItem { item_id: "i001".into(), log_date: d }), Level::OnAir);
        assert_eq!(level_of(&Command::PlayNow { item_id: "i001".into(), log_date: d }), Level::OnAir);
        assert_eq!(level_of(&Command::Resume), Level::OnAir);
        assert_eq!(level_of(&Command::Stop), Level::Person);
        assert!(Level::Read < Level::Plan && Level::Plan < Level::OnAir && Level::OnAir < Level::Person);
    }

    fn settings(runtime: &Path, keys: Option<&Path>) -> Settings {
        let keys = keys.map(|k| format!(r#""keys_dir": {:?},"#, k.to_str().unwrap())).unwrap_or_default();
        crate::settings::parse(&format!(r#"{{"runtime_dir": {:?}, {keys} "stations": []}}"#, runtime.to_str().unwrap()), runtime).unwrap()
    }

    #[test]
    fn keys_are_created_once_and_differ() {
        let tmp = tempfile::tempdir().unwrap();
        let s = settings(&tmp.path().join("run"), Some(&tmp.path().join("keys")));
        let k1 = load_or_create_keys(&s).unwrap();
        let assistant = k1.assistant.clone().expect("a keys folder gives an assistant's key");
        assert_eq!(k1.operator.len(), 64);
        assert_eq!(assistant.len(), 64);
        assert_ne!(k1.operator, assistant);
        assert!(tmp.path().join("keys").join(OPERATOR_KEY_FILE).is_file());
        assert!(tmp.path().join("keys").join(ASSISTANT_KEY_FILE).is_file());
        // Read back, not made again.
        assert_eq!(load_or_create_keys(&s).unwrap(), k1);
        // Not the old single key.
        assert!(!tmp.path().join("run").join(crate::api::TOKEN_FILE).exists());
        #[cfg(unix)]
        for f in [OPERATOR_KEY_FILE, ASSISTANT_KEY_FILE] {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(tmp.path().join("keys").join(f)).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{f}");
        }
        // Without a keys folder: one key, the person's, in the runtime folder.
        let s = settings(&tmp.path().join("run2"), None);
        let k = load_or_create_keys(&s).unwrap();
        assert_eq!(k.assistant, None);
        assert_eq!(std::fs::read_to_string(tmp.path().join("run2").join(crate::api::TOKEN_FILE)).unwrap().trim(), k.operator);
    }

    #[test]
    fn the_stub_switch_is_off_and_nothing_waits() {
        let tmp = tempfile::tempdir().unwrap();
        let a = AccessShared::new(tmp.path());
        assert!(!a.assistant_on_air());
        assert!(a.waiting().is_empty());
    }
}
