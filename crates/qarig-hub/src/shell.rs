//! A script for a machine's own shell (`RunRequest.shell`, ADR 0038).
//!
//! The hub turns it into a program with its arguments, so nodes of any version run it like
//! every other command. The shells are those a system always has: a newer PowerShell or a
//! `bash` may be missing, or be one that a program in the background cannot start.

use qarig_protocol::domain::Platform;
use qarig_protocol::node::NodeInfo;
use rusqlite::{Connection, OptionalExtension};

use crate::core::Fail;

/// Windows PowerShell ends with 1 whatever the last program ended with, so its exit code is
/// passed on, as `sh` does. A program that ended with 0 but wrote to a redirected stderr
/// (`git fetch 2>&1`) counts as failed there; here it does not. On a line of its own: the
/// script may end in a comment.
const PASS_EXIT_CODE: &str = "\nif (-not $?) { if ($LASTEXITCODE) { exit $LASTEXITCODE } \
     elseif ($LASTEXITCODE -eq 0 -and $Error[0].FullyQualifiedErrorId -like 'NativeCommandError*') \
     { exit 0 } else { exit 1 } }";

/// The longest script for Windows, in UTF-16 units with what quoting adds: the system refuses
/// a command line of 32,767.
const MAX_WINDOWS_UNITS: usize = 30_000;

/// The program and arguments that run `script` on `node`.
pub(crate) fn command(conn: &Connection, node: &str, script: &str) -> Result<Vec<String>, Fail> {
    let info: Option<String> = conn
        .query_row("SELECT info_json FROM nodes WHERE name = ?1", [node], |r| {
            r.get(0)
        })
        .optional()?
        .flatten();
    let Some(info) = info else {
        // Not a node, or one that never connected: the matching that follows says which it lacks.
        return Ok(on(Platform::Linux, script));
    };
    let platform = serde_json::from_str::<NodeInfo>(&info)
        .ok()
        .and_then(|info| info.os.platform);
    match platform {
        Some(Platform::Windows) if quoted_units(script) > MAX_WINDOWS_UNITS => Err(Fail::invalid(
            Some("command"),
            "the script is too long for a command line on Windows: send it as a file and run that"
                .to_owned(),
        )),
        Some(platform) => Ok(on(platform, script)),
        None => Err(Fail::invalid(
            Some("shell"),
            format!(
                "the system of node `{node}` is not known, so neither is its shell: name the program instead"
            ),
        )),
    }
}

/// How long `script` gets at most when it is quoted: `"` and `\\` may be written twice.
fn quoted_units(script: &str) -> usize {
    script.encode_utf16().count() + script.matches(['"', '\\']).count()
}

fn on(platform: Platform, script: &str) -> Vec<String> {
    match platform {
        Platform::Windows => [
            "powershell",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
        ]
        .into_iter()
        .map(str::to_owned)
        .chain([format!("{script}{PASS_EXIT_CODE}")])
        .collect(),
        _ => vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_system_gets_the_shell_it_always_has() {
        assert_eq!(on(Platform::Macos, "a | b"), ["sh", "-c", "a | b"]);
        assert_eq!(on(Platform::Linux, "a | b"), ["sh", "-c", "a | b"]);
        let windows = on(Platform::Windows, "a | b # why");
        assert_eq!(windows[0], "powershell");
        assert!(windows[6].starts_with("a | b # why\n"), "{windows:?}");
        assert_eq!(quoted_units("a\"\\\u{1f600}"), 7);
    }
}
