//! Who is asking, and how much a command may change: the two keys of the control API (the
//! person's and the assistant's), the [`Principal`] each one stands for, and the [`Level`] of
//! every command. What the assistant may do with each level, the station's switch and the
//! requests that wait for a person are track A's ([`AccessShared`] is the place for them).

use crate::alarm_text::{AlarmText, Todo};
use crate::commands::{Command, Request};
use crate::settings::Settings;
use serde_json::Value;
use std::fmt;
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

/// The keys the control API knows. Its `Debug` never shows them.
#[derive(Clone, PartialEq, Eq)]
pub struct Keys {
    /// [`Principal::Operator`].
    pub operator: String,
    /// [`Principal::Assistant`] (None: no keys folder, so there is no assistant's key).
    pub assistant: Option<String>,
}

impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Keys").field("operator", &"(hidden)").field("assistant", &self.assistant.as_ref().map(|_| "(hidden)")).finish()
    }
}

impl Keys {
    /// The one key of a setup without a keys folder: the person's.
    pub fn operator_only(operator: String) -> Keys {
        Keys { operator, assistant: None }
    }
}

/// The keys as the settings say: with `keys_dir`, `operator.key` in it and the assistant's key
/// in `assistant_key` (default `assistant.key` in the same folder); without, today's single key
/// in `<runtime dir>/api-token`, the person's. A key file that is missing or does not hold a
/// key is replaced by a new one (32 random bytes in hex, readable by its user only). A key file
/// is never removed or remade because of who can read it: see [`key_warnings`].
///
/// Refuses to start when both files hold the same key: the API could not tell the person from
/// the assistant.
pub fn load_or_create_keys(settings: &Settings) -> io::Result<Keys> {
    let Some(assistant) = settings.assistant_key_path() else {
        return crate::api::load_or_create_token(&settings.runtime_dir).map(Keys::operator_only);
    };
    let operator_path = settings.operator_key_path();
    let operator = load_at(&operator_path)?;
    let assistant_key = load_at(&assistant)?;
    if operator == assistant_key {
        return Err(io::Error::other(format!(
            "the person's key ({}) and the assistant's key ({}) are the same, so Aired could not tell \
             them apart. Delete the assistant's key file and start Aired again: a new key is made.",
            operator_path.display(),
            assistant.display()
        )));
    }
    Ok(Keys { operator, assistant: Some(assistant_key) })
}

fn load_at(path: &Path) -> io::Result<String> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let file = path.file_name().and_then(|f| f.to_str()).ok_or_else(|| io::Error::other(format!("{} is not a file name", path.display())))?;
    crate::api::load_or_create_key(dir, file)
}

/// What `--check` says about who can read the key files (empty: nothing to say). Reads only
/// the files' permissions; never makes or changes one.
///
/// - The person's key can be read by other users (Unix: group or other bits, or another owner).
/// - This account can read both keys: an assistant running as this account could read the
///   person's key and use it. The key split is a check made by the API; a program that runs as
///   the same user and can read files is outside what it can stop.
pub fn key_warnings(settings: &Settings) -> Vec<String> {
    let mut out = Vec::new();
    let operator = settings.operator_key_path();
    if crate::api::readable_by_others(&operator) {
        out.push(format!(
            "warning: the person's key ({}) can be read by other users of this computer. Only the account Aired runs as \
             (and administrators) should be able to read it.",
            operator.display()
        ));
    }
    if let Some(assistant) = settings.assistant_key_path() {
        if !crate::api::is_superuser() && readable(&operator) && readable(&assistant) {
            out.push(format!(
                "warning: this account can read both the person's key ({}) and the assistant's key ({}), so an assistant \
                 running as this user could read the person's key and do anything a person can. Keep the person's key \
                 where the assistant's account cannot read it (see \"The two keys\" in docs/engine/station.md).",
                operator.display(),
                assistant.display()
            ));
        }
    }
    out
}

/// The alarm the supervisor raises at start when the person's key can be read by other users
/// (None: it cannot, or this system cannot tell).
pub fn operator_key_alarm(settings: &Settings) -> Option<AlarmText> {
    let path = settings.operator_key_path();
    crate::api::readable_by_others(&path).then(|| {
        AlarmText::new(
            format!("The person's key ({}) can be read by other users of this computer.", path.display()),
            "Aired keeps using it and has not changed the file.",
            Todo::Do("Make the file readable only by the account Aired runs as, then start Aired again.".to_owned()),
        )
    })
}

/// The alarm key of [`operator_key_alarm`].
pub const OPERATOR_KEY_ALARM: &str = "person_key_readable";

fn readable(path: &Path) -> bool {
    std::fs::File::open(path).is_ok()
}

/// What the API does with a command, decided before the station hears of it ([`gate`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Gate {
    /// Hand it to the station.
    Go,
    /// Do not: answer `status` (403, or 429 for too many asks) with `{"error": words, "code"}`.
    /// The API audits it as refused, with the code.
    Refuse { status: u16, code: &'static str, words: String },
    /// Do not hand it on now: answer `status` (such as 202, waiting for a person) with `body`.
    /// Whatever the gate did (asked a person, say) it has audited itself.
    Answer { status: u16, body: Value },
}

/// The code of a command the assistant's key may never send.
pub const NEVER_FOR_ASSISTANT: &str = "never_for_assistant";
/// The code of a command the assistant's key may not send (yet: until track A decides).
pub const NOT_FOR_ASSISTANT: &str = "not_for_assistant";

/// The one place a command is checked against who sends it, after the request is checked and
/// before the station is given it. Every command the API takes goes through here.
///
/// Today: the person's key may send everything; the assistant's key nothing (fail closed). A
/// stop is refused with [`NEVER_FOR_ASSISTANT`], everything else with [`NOT_FOR_ASSISTANT`].
/// Track A replaces this body (the levels, the switch, asking a person, the limits) without
/// changing its shape.
pub fn gate(req: &Request, access: Option<&AccessShared>) -> Gate {
    let _ = access;
    match req.principal {
        Principal::Operator => Gate::Go,
        Principal::Assistant => match level_of(&req.command) {
            Level::Person => Gate::Refuse {
                status: 403,
                code: NEVER_FOR_ASSISTANT,
                words: "An assistant can never stop a station. A person can press Stop on the Aired page.".to_owned(),
            },
            Level::Read | Level::Plan | Level::OnAir => Gate::Refuse {
                status: 403,
                code: NOT_FOR_ASSISTANT,
                words: "Not done. The assistant's key cannot send commands to a station yet. A person can do this from \
                        the Aired page."
                    .to_owned(),
            },
        },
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
    fn keys_debug_hides_the_keys() {
        let k = Keys { operator: "a".repeat(64), assistant: Some("b".repeat(64)) };
        let text = format!("{k:?}");
        assert!(!text.contains(&"a".repeat(8)) && !text.contains(&"b".repeat(8)), "{text}");
    }

    #[test]
    fn identical_keys_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let s = settings(&tmp.path().join("run"), Some(&tmp.path().join("keys")));
        let k = load_or_create_keys(&s).unwrap();
        std::fs::write(tmp.path().join("keys").join(ASSISTANT_KEY_FILE), format!("{}\n", k.operator)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(tmp.path().join("keys").join(ASSISTANT_KEY_FILE), std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let e = load_or_create_keys(&s).unwrap_err().to_string();
        assert!(e.contains("same"), "{e}");
    }

    /// A key file others can read is kept as it is (an installer may have set it so); the
    /// person's key is warned about, never silently remade.
    #[cfg(unix)]
    #[test]
    fn a_readable_key_file_is_kept() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let s = settings(&tmp.path().join("run"), Some(&tmp.path().join("keys")));
        let k = load_or_create_keys(&s).unwrap();
        for f in [OPERATOR_KEY_FILE, ASSISTANT_KEY_FILE] {
            std::fs::set_permissions(tmp.path().join("keys").join(f), std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        assert_eq!(load_or_create_keys(&s).unwrap(), k);
        for f in [OPERATOR_KEY_FILE, ASSISTANT_KEY_FILE] {
            let mode = std::fs::metadata(tmp.path().join("keys").join(f)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o644, "{f} left as it was");
        }
        let alarm = operator_key_alarm(&s).expect("an alarm for the person's key");
        assert!(alarm.one_line().contains("can be read by other users"), "{}", alarm.one_line());
        // Only the person's key matters: the assistant's may be widened by an installer.
        std::fs::set_permissions(tmp.path().join("keys").join(OPERATOR_KEY_FILE), std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(operator_key_alarm(&s).is_none());
    }

    #[test]
    fn the_gate_lets_the_person_through_and_refuses_the_assistant() {
        let d = date!(2026 - 12 - 11);
        let all = [
            Command::ReloadLog { date: None },
            Command::Skip,
            Command::SkipItem { item_id: "i001".into(), log_date: d },
            Command::PlayNow { item_id: "i001".into(), log_date: d },
            Command::Resume,
            Command::Stop,
        ];
        for c in all {
            let req = |principal| Request {
                command: c.clone(),
                who: "x".into(),
                reason: "y".into(),
                source: "api".into(),
                request_id: None,
                principal,
                confirmed_by: None,
            };
            assert_eq!(gate(&req(Principal::Operator), None), Gate::Go, "{c:?}");
            let Gate::Refuse { status, code, .. } = gate(&req(Principal::Assistant), None) else { panic!("{c:?} let through") };
            let want = if c == Command::Stop { NEVER_FOR_ASSISTANT } else { NOT_FOR_ASSISTANT };
            assert_eq!((status, code), (403, want), "{c:?}");
        }
    }

    #[test]
    fn the_stub_switch_is_off_and_nothing_waits() {
        let tmp = tempfile::tempdir().unwrap();
        let a = AccessShared::new(tmp.path());
        assert!(!a.assistant_on_air());
        assert!(a.waiting().is_empty());
    }
}
