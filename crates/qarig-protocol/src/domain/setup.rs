use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// The most steps a setup may have.
pub const MAX_SETUP_STEPS: usize = 32;

/// The longest name of a step.
pub const MAX_SETUP_NAME_BYTES: usize = 100;

/// How long a setup may take when the dispatch does not say.
pub const DEFAULT_SETUP_TIMEOUT_S: u64 = 2 * 60 * 60;

/// One step of what has to be done in a job's directory before its agent starts, for example
/// installing the dependencies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetupStep {
    /// What it does, in a few words, for example `install the dependencies`.
    pub name: String,
    /// The program and its arguments, for example `["pnpm", "install"]`. No shell reads them;
    /// for pipes or variables name one: `["powershell", "-NoProfile", "-Command", "..."]` on
    /// Windows, `["sh", "-c", "..."]` elsewhere. Every step is a process of its own: what it sets in its environment is gone afterwards, and what it
    /// leaves running is ended.
    pub command: Vec<String>,
    /// Where it runs: a directory in the job's, for example `apps/web`. Default: the job's
    /// directory itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}

impl SetupStep {
    /// Why the step cannot be run, if it cannot.
    pub fn problem(&self) -> Option<String> {
        if self.name.trim().is_empty() || self.name.len() > MAX_SETUP_NAME_BYTES {
            return Some(format!(
                "a step's `name` must have 1 to {MAX_SETUP_NAME_BYTES} bytes"
            ));
        }
        let name = self.name.escape_debug();
        if self
            .command
            .first()
            .is_none_or(|program| program.trim().is_empty())
        {
            return Some(format!(
                "the `command` of step `{name}` must name a program, then its arguments"
            ));
        }
        if self.command.iter().any(|part| part.contains('\0')) {
            return Some(format!("the `command` of step `{name}` contains NUL"));
        }
        let inside = |dir: &str| {
            !dir.is_empty()
                && !dir.contains([':', '\0'])
                && !dir.starts_with(['/', '\\'])
                && !dir.split(['/', '\\']).any(|part| part == "..")
        };
        if self.dir.as_deref().is_some_and(|dir| !inside(dir)) {
            return Some(format!(
                "the `dir` of step `{name}` must be a directory in the job's, without `..`"
            ));
        }
        None
    }
}

/// What a node runs as a setup: the prompt of its job, as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetupPlan {
    /// All its steps, in order.
    pub steps: Vec<SetupStep>,
    /// How many of them, from the first on, an earlier setup finished in the same directory.
    pub done: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(name: &str, command: &[&str], dir: Option<&str>) -> SetupStep {
        SetupStep {
            name: name.to_owned(),
            command: command.iter().map(|part| (*part).to_owned()).collect(),
            dir: dir.map(str::to_owned),
        }
    }

    #[test]
    fn steps_name_a_program_and_stay_in_the_directory() {
        for dir in [None, Some("apps/web"), Some("a..b"), Some(".")] {
            assert_eq!(step("install", &["pnpm", "i"], dir).problem(), None);
        }
        for dir in [
            "",
            "/etc",
            "\\x",
            "C:/x",
            "C:x",
            "../x",
            "a/../../x",
            "a\\..",
        ] {
            assert!(step("x", &["a"], Some(dir)).problem().is_some(), "{dir}");
        }
        assert!(step("", &["a"], None).problem().is_some());
        assert!(step("x", &[], None).problem().is_some());
        assert!(step("x", &[" "], None).problem().is_some());
        assert!(step("x", &["a", "b\0"], None).problem().is_some());
        assert!(step(&"x".repeat(101), &["a"], None).problem().is_some());
    }
}
