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
/// in `<runtime dir>/api-token`, the person's.
///
/// - A key is made (32 random bytes in hex, readable by its user only) where no file is.
/// - In the keys folder and at `assistant_key`, a file that does not hold a key is refused and
///   left as it is ([`crate::api::load_or_create_key_at`]); the older `api-token` is replaced,
///   as before.
/// - A key file is never removed or remade because of who can read it: see [`key_warnings`].
///
/// Refuses (the API does not start) when the person's key cannot be trusted (Unix: a link, not
/// a plain file, another user's, or one other users may change: [`crate::api::untrusted_because`];
/// or its folder another user's, or one every user may change: [`crate::api::folder_untrusted_because`]),
/// and when both files hold the same key: the API could not tell the person from the assistant.
pub fn load_or_create_keys(settings: &Settings) -> io::Result<Keys> {
    use crate::api::{Whose, load_or_make};
    let operator_path = settings.operator_key_path();
    let Some(assistant) = settings.assistant_key_path() else {
        // The older single key: replaced when it does not hold one, as before.
        return load_or_make(&operator_path, Whose::Person, true).map(Keys::operator_only);
    };
    let operator = load_or_make(&operator_path, Whose::Person, false)?;
    let assistant_key = load_or_make(&assistant, Whose::Other, false)?;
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
    /// Do not hand it on now: answer `status` with `body`. Only 202 (waiting for a person,
    /// audited by the API as `asked`) and 429 (too many asks, audited as `refused` with the
    /// body's `error`) are taken; any other status is answered 500, audited as refused (and
    /// panics in a debug build).
    Answer { status: u16, body: Value },
}

/// The code of a command the assistant's key may never send.
pub const NEVER_FOR_ASSISTANT: &str = "never_for_assistant";
/// The words of [`NEVER_FOR_ASSISTANT`].
pub const NEVER_FOR_ASSISTANT_WORDS: &str = "An assistant can never stop a station. A person can press Stop on the Aired page.";
/// The code of a route only a person may use (the switch, Allow / Don't allow, every setup
/// route), answered 403 to the assistant's key.
pub const PERSON_ONLY: &str = "person_only";
/// The words of [`PERSON_ONLY`].
pub const PERSON_ONLY_WORDS: &str =
    "Only a person can do this, from the Aired page. The assistant's key cannot.";
/// The code of a route that answers only a request made on the computer Aired runs on (setup),
/// answered 403 to a request from another computer.
pub const THIS_PC_ONLY: &str = "this_pc_only";
/// The words of [`THIS_PC_ONLY`].
pub const THIS_PC_ONLY_WORDS: &str =
    "This can only be done on the computer Aired runs on. Open the Aired page on that computer.";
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
            Level::Person => Gate::Refuse { status: 403, code: NEVER_FOR_ASSISTANT, words: NEVER_FOR_ASSISTANT_WORDS.to_owned() },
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
    fn whose_key_file_can_be_trusted() {
        use crate::api::untrusted_because;
        let me = 1000;
        assert_eq!(untrusted_because(false, true, me, me, 0o100600), None);
        assert_eq!(untrusted_because(false, true, me, me, 0o100644), None, "readable is only warned about");
        assert_eq!(untrusted_because(false, true, 0, me, 0o100600), None, "root's is accepted");
        assert_eq!(untrusted_because(false, true, 1001, me, 0o100600), Some("belongs to another user of this computer"));
        for mode in [0o100620, 0o100602, 0o100666] {
            assert_eq!(untrusted_because(false, true, me, me, mode), Some("can be changed by other users of this computer"), "{mode:o}");
        }
        assert_eq!(untrusted_because(true, false, me, me, 0o120777), Some("is a link to another file"));
        assert_eq!(untrusted_because(false, false, me, me, 0o040700), Some("is not a plain file"));
    }

    /// A person's key someone else could have put there is not used: the API does not start,
    /// and the file is left as it is.
    #[cfg(unix)]
    #[test]
    fn a_person_key_others_could_replace_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let s = settings(&tmp.path().join("run"), Some(&tmp.path().join("keys")));
        let k = load_or_create_keys(&s).unwrap();
        let op = tmp.path().join("keys").join(OPERATOR_KEY_FILE);
        for mode in [0o620, 0o602] {
            std::fs::set_permissions(&op, std::fs::Permissions::from_mode(mode)).unwrap();
            let e = load_or_create_keys(&s).unwrap_err().to_string();
            assert!(e.contains("can be changed by other users") && e.contains("cannot trust"), "{e}");
            assert_eq!(std::fs::metadata(&op).unwrap().permissions().mode() & 0o777, mode, "left as it was");
            assert_eq!(std::fs::read_to_string(&op).unwrap().trim(), k.operator);
        }
        std::fs::set_permissions(&op, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(load_or_create_keys(&s).unwrap(), k);
        // A link, even to a file of ours holding a key.
        let elsewhere = tmp.path().join("planted.key");
        std::fs::rename(&op, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &op).unwrap();
        let e = load_or_create_keys(&s).unwrap_err().to_string();
        assert!(e.contains("is a link"), "{e}");
        assert!(std::fs::symlink_metadata(&op).unwrap().file_type().is_symlink(), "left as it was");
        std::fs::remove_file(&op).unwrap();
        // A folder in its place.
        std::fs::create_dir(&op).unwrap();
        assert!(load_or_create_keys(&s).unwrap_err().to_string().contains("not a plain file"));
        std::fs::remove_dir(&op).unwrap();
        // The older single key, by the same rule.
        let old = settings(&tmp.path().join("run-old"), None);
        let t = load_or_create_keys(&old).unwrap().operator;
        let token = tmp.path().join("run-old").join(crate::api::TOKEN_FILE);
        std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o660)).unwrap();
        assert!(load_or_create_keys(&old).unwrap_err().to_string().contains("can be changed by other users"));
        assert_eq!(std::fs::read_to_string(&token).unwrap().trim(), t);
    }

    /// A key path from the settings that names a file holding something else (here the
    /// settings themselves) never loses that file: refused, named, untouched. A key is made
    /// only where no file is.
    #[test]
    fn a_key_path_never_replaces_a_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("aired.json");
        let text = r#"{"runtime_dir": "run", "keys_dir": "keys", "assistant_key": "aired.json", "stations": []}"#;
        std::fs::write(&file, text).unwrap();
        let s = crate::settings::load(&file).unwrap();
        let e = load_or_create_keys(&s).unwrap_err().to_string();
        assert!(e.contains("aired.json") && e.contains("does not hold a key") && e.contains("left it as it is"), "{e}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text, "the settings are untouched");
        assert!(!tmp.path().join("aired.json.tmp").exists());

        // The same in the keys folder: a file that is not a key stays.
        let s = settings(&tmp.path().join("run2"), Some(&tmp.path().join("keys2")));
        std::fs::create_dir_all(tmp.path().join("keys2")).unwrap();
        let assistant = tmp.path().join("keys2").join(ASSISTANT_KEY_FILE);
        std::fs::write(&assistant, "my notes\n").unwrap();
        let e = load_or_create_keys(&s).unwrap_err().to_string();
        assert!(e.contains(ASSISTANT_KEY_FILE), "{e}");
        assert_eq!(std::fs::read_to_string(&assistant).unwrap(), "my notes\n");
        // Gone: made afresh.
        std::fs::remove_file(&assistant).unwrap();
        let k = load_or_create_keys(&s).unwrap();
        assert_eq!(std::fs::read_to_string(&assistant).unwrap().trim(), k.assistant.unwrap());
    }

    /// A key file is only ever a small plain file: a pipe, a device, a folder or a huge file
    /// named by the settings is refused at once (never waited on, never read whole), and left.
    #[cfg(unix)]
    #[test]
    fn a_key_file_is_a_small_plain_file() {
        use std::time::{Duration, Instant};
        let tmp = tempfile::tempdir().unwrap();
        let fifo = tmp.path().join("pipe");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid C string and a plain mode.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let big = tmp.path().join("big");
        std::fs::write(&big, "a".repeat(1 << 20)).unwrap();
        let folder = tmp.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        for (what, path) in [("pipe", fifo.as_path()), ("device", Path::new("/dev/zero")), ("folder", folder.as_path()), ("big", big.as_path())] {
            let file = tmp.path().join(format!("{what}.json"));
            std::fs::write(&file, format!(r#"{{"runtime_dir": "run", "keys_dir": "keys", "assistant_key": {:?}}}"#, path.to_str().unwrap())).unwrap();
            let s = crate::settings::load(&file).unwrap();
            let started = Instant::now();
            let e = load_or_create_keys(&s).unwrap_err().to_string();
            assert!(started.elapsed() < Duration::from_secs(2), "{what}: {:?}", started.elapsed());
            let want = if what == "big" { "does not hold a key" } else { "is not a plain file" };
            assert!(e.contains(want), "{what}: {e}");
        }
        assert_eq!(std::fs::metadata(&big).unwrap().len(), 1 << 20, "left as it was");
        // The person's key as a pipe: refused, as not to be trusted.
        let s = settings(&tmp.path().join("run2"), Some(&tmp.path().join("keys2")));
        std::fs::create_dir_all(tmp.path().join("keys2")).unwrap();
        let op = std::ffi::CString::new(tmp.path().join("keys2").join(OPERATOR_KEY_FILE).to_str().unwrap()).unwrap();
        // SAFETY: as above.
        assert_eq!(unsafe { libc::mkfifo(op.as_ptr(), 0o600) }, 0);
        let e = load_or_create_keys(&s).unwrap_err().to_string();
        assert!(e.contains("not a plain file") && e.contains("cannot trust"), "{e}");
    }

    /// The folder of the person's key: one every user may change (without the sticky bit) is
    /// refused; one its group may change is accepted (a group of one's own is common).
    #[test]
    fn whose_key_folder_can_be_trusted() {
        use crate::api::folder_untrusted_because;
        let me = 1000;
        assert_eq!(folder_untrusted_because(me, me, 0o040700), None);
        assert_eq!(folder_untrusted_because(me, me, 0o040775), None);
        assert_eq!(folder_untrusted_because(0, me, 0o040755), None);
        assert_eq!(folder_untrusted_because(me, me, 0o041777), None, "sticky, like /tmp");
        assert!(folder_untrusted_because(me, me, 0o040777).unwrap().contains("every user"));
        assert!(folder_untrusted_because(1001, me, 0o040700).unwrap().contains("another user"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let tmp = tempfile::tempdir().unwrap();
            let s = settings(&tmp.path().join("run"), Some(&tmp.path().join("keys")));
            let k = load_or_create_keys(&s).unwrap();
            let keys = tmp.path().join("keys");
            std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o777)).unwrap();
            let e = load_or_create_keys(&s).unwrap_err().to_string();
            assert!(e.contains("every user") && e.contains("cannot trust"), "{e}");
            std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o770)).unwrap();
            assert_eq!(load_or_create_keys(&s).unwrap(), k);
        }
    }

    /// Only the key makes a request the person's: no source file but `api/auth.rs` writes
    /// `Principal::Operator` as a value (a `match` arm naming it is fine, and so are comments
    /// and tests). See the rule on [`Request::principal`].
    #[test]
    fn nothing_but_the_key_makes_an_operator() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![src.clone()];
        let mut found = Vec::new();
        while let Some(p) = files.pop() {
            if p.is_dir() {
                files.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            if p.extension().is_none_or(|e| e != "rs") || p.ends_with("api/auth.rs") {
                continue;
            }
            // Line ends as Unix writes them, whatever the checkout did.
            let text = std::fs::read_to_string(&p).unwrap().replace("\r\n", "\n");
            // The code before the file's test module.
            let code = text.split("#[cfg(test)]\nmod tests").next().unwrap();
            for (n, line) in code.lines().enumerate() {
                let line = line.split("//").next().unwrap();
                let as_value = line.match_indices("Operator").any(|(i, _)| {
                    let before = &line[..i];
                    let after = line[i + "Operator".len()..].trim_start();
                    (before.ends_with("Principal::") || before.ends_with("Self::"))
                        && !after.starts_with("=>")
                        && !after.starts_with('|')
                });
                let imported = line.contains("Principal::{") || line.contains("Principal::*");
                if as_value || imported {
                    found.push(format!("{}:{}: {}", p.display(), n + 1, line.trim()));
                }
            }
        }
        assert!(found.is_empty(), "Principal::Operator made outside api/auth.rs:\n{}", found.join("\n"));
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
