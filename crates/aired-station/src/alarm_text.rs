//! An alarm's words, in three parts: what happened, what Aired is doing about it, and what (if
//! anything) the person should do. A new alarm is raised with an [`AlarmText`]
//! ([`crate::alarms::Alarms::raise_text`]), so none can leave a part out.

use serde_json::{Value, json};

/// What the person should do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Todo {
    /// Nothing: Aired deals with it.
    Nothing,
    /// This, in a sentence.
    Do(String),
}

/// The sentence [`Todo::Nothing`] reads as.
pub const NOTHING_TO_DO: &str = "You do not need to do anything.";

impl Todo {
    /// The sentence for the person.
    pub fn sentence(&self) -> &str {
        match self {
            Todo::Nothing => NOTHING_TO_DO,
            Todo::Do(s) => s,
        }
    }
}

/// An alarm's words, in three parts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlarmText {
    /// What happened, in a sentence.
    pub happened: String,
    /// What Aired is doing about it, in a sentence.
    pub doing: String,
    pub todo: Todo,
}

impl AlarmText {
    /// The three parts. `happened` and `doing` must say something: an empty one panics in a
    /// debug build (a test catches it) and is kept as it is in a release build.
    pub fn new(happened: impl Into<String>, doing: impl Into<String>, todo: Todo) -> AlarmText {
        let (happened, doing) = (happened.into(), doing.into());
        debug_assert!(!happened.trim().is_empty(), "an alarm must say what happened");
        debug_assert!(!doing.trim().is_empty(), "an alarm must say what Aired is doing about it");
        AlarmText { happened, doing, todo }
    }

    /// The three parts as one text: "<happened> <doing> <todo sentence>".
    pub fn one_line(&self) -> String {
        format!("{} {} {}", self.happened.trim(), self.doing.trim(), self.todo.sentence().trim())
    }

    /// `"happened"`, `"doing"` and `"todo"` (the sentence), for an alarm's JSON.
    pub fn parts_json(&self) -> Value {
        json!({"happened": self.happened, "doing": self.doing, "todo": self.todo.sentence()})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "what happened")]
    fn empty_happened_panics_in_debug() {
        let _ = AlarmText::new(" ", "Aired plays the fallback audio.", Todo::Nothing);
    }

    #[test]
    fn nothing_to_do_reads_plainly() {
        let t = AlarmText::new("The main sound output stopped.", "Aired started it again.", Todo::Nothing);
        assert_eq!(t.one_line(), "The main sound output stopped. Aired started it again. You do not need to do anything.");
        assert!(t.one_line().ends_with("You do not need to do anything."));
        let t = AlarmText::new(
            "The sound device \"USB Audio\" is missing.",
            "Aired keeps looking for it.",
            Todo::Do("Check its cable, or pick the device again in setup.".into()),
        );
        assert!(t.one_line().ends_with("Check its cable, or pick the device again in setup."));
        assert_eq!(t.parts_json()["todo"], "Check its cable, or pick the device again in setup.");
    }

    #[test]
    fn raised_with_three_parts_shows_them() {
        use crate::alarms::{AlarmOps, AlarmSink, Alarms, Severity};
        use crate::status::alarm_json;
        let dir = tempfile::tempdir().unwrap();
        let mut a = Alarms::open(dir.path(), Some("wtst"));
        let t = AlarmText::new("Output main stopped.", "Aired is starting it again.", Todo::Nothing);
        a.raise_text("output-down:main", Severity::Warning, &t);
        a.raise("engine-down:a", Severity::Warning, "Engine A has stopped.");
        let mut ops = AlarmOps::default();
        ops.hold_text("disk", Severity::Critical, &AlarmText::new("The disk is full.", "Aired keeps playing.", Todo::Do("Free some space.".into())));
        ops.apply(&mut a);
        let by_key = |k: &str| a.active().into_iter().find(|x| x.key == k).map(|x| alarm_json(&x)).unwrap();
        let j = by_key("output-down:main");
        assert_eq!(j["text"], t.one_line());
        assert_eq!((j["happened"].as_str(), j["doing"].as_str()), (Some("Output main stopped."), Some("Aired is starting it again.")));
        assert_eq!(j["todo"], NOTHING_TO_DO);
        let j = by_key("engine-down:a");
        assert_eq!((&j["happened"], &j["doing"], &j["todo"]), (&Value::Null, &Value::Null, &Value::Null));
        assert_eq!(by_key("disk")["todo"], "Free some space.");
    }
}
