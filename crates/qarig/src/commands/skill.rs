//! `qarig skill`: what an agent has to know to use qarig from the command line, as an Agent Skill
//! (ADR 0038). MCP clients get the same from the server's instructions.
//!
//! An installed copy begins its text with [`MARK`]; as long as it does, `qarig up --install` keeps
//! it at its own version. Without the line it is the user's.

use std::path::{Path, PathBuf};

use anyhow::Context;
use serde_json::json;

use crate::cli::{SkillArgs, SkillClient};
use crate::failure::Failure;
use crate::output::Output;

const SKILL: &str = include_str!("../samples/skill.md");

const MARK: &str =
    "<!-- Kept up to date by qarig. To change this file, delete this line first. -->";

/// The end of the header, after which the text begins.
const HEADER_END: &str = "\n---\n";

/// What is written to a file.
fn installed_text() -> String {
    SKILL.replacen(HEADER_END, &format!("{HEADER_END}\n{MARK}\n"), 1)
}

/// The file in a client's directory of skills.
fn file_in(skills: &Path) -> PathBuf {
    skills.join("qarig").join("SKILL.md")
}

/// Where a client looks for the user's own skills.
fn skills_dir(client: SkillClient) -> Option<PathBuf> {
    match client {
        SkillClient::Claude => std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|home| home.join(".claude")))
            .map(|dir| dir.join("skills")),
        SkillClient::Codex => std::env::home_dir().map(|home| home.join(".agents").join("skills")),
    }
}

/// Runs the command.
pub fn skill(args: SkillArgs, out: Output) -> Result<u8, Failure> {
    let mut files = Vec::new();
    for client in args.install {
        let dir = skills_dir(client).context("the home directory is not known: use --dir")?;
        files.push(file_in(&dir));
    }
    files.extend(args.dir.iter().map(|dir| file_in(dir)));
    if files.is_empty() {
        if out.json {
            out.print_json(&json!({ "skill": SKILL }));
        } else {
            print!("{SKILL}");
        }
        return Ok(0);
    }
    for file in &files {
        // All or none: say so before anything is written.
        if !args.force && is_users_own(file)? {
            return Err(Failure::invalid(
                Some("force"),
                format!(
                    "{} is not kept by qarig; --force overwrites it",
                    file.display()
                ),
            ));
        }
    }
    for file in &files {
        write(file)?;
    }
    if out.json {
        out.print_json(&json!({ "written": files }));
    } else {
        for file in &files {
            println!("wrote {}", file.display());
        }
    }
    Ok(0)
}

/// Brings the copies `qarig skill --install` wrote up to this version. A failure is only logged:
/// it must not fail the installation it is part of.
pub fn refresh() {
    let dirs = [SkillClient::Claude, SkillClient::Codex].map(skills_dir);
    for file in dirs.into_iter().flatten().map(|dir| file_in(&dir)) {
        if let Err(e) = refresh_file(&file) {
            tracing::warn!("cannot update {}: {e:#}", file.display());
        }
    }
}

fn refresh_file(file: &Path) -> anyhow::Result<()> {
    match read(file)? {
        Some(text) if kept(&text) && text != installed_text() => write(file),
        _ => Ok(()),
    }
}

fn kept(text: &str) -> bool {
    text.lines().any(|line| line.trim_end() == MARK)
}

fn is_users_own(file: &Path) -> anyhow::Result<bool> {
    Ok(read(file)?.is_some_and(|text| !kept(&text)))
}

fn read(file: &Path) -> anyhow::Result<Option<String>> {
    match std::fs::read(file) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", file.display())),
    }
}

fn write(file: &Path) -> anyhow::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    // Whole or not at all: half a file has no line that says qarig keeps it. A link stays one.
    let file = &std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let new = file.with_extension("md.new");
    std::fs::write(&new, installed_text())
        .and_then(|()| std::fs::rename(&new, file))
        .with_context(|| format!("cannot write {}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_copy_qarig_keeps_is_updated() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let file = file_in(dir.path());
        let read = || std::fs::read_to_string(&file).unwrap_or_default();
        let put = |text: &str| std::fs::write(&file, text).unwrap_or_else(|e| panic!("{e}"));

        // Not installed: an upgrade does not install it.
        refresh_file(&file).unwrap_or_else(|e| panic!("{e}"));
        assert!(!file.exists());
        let files = || std::fs::read_dir(file.parent().unwrap_or(&file)).map(Iterator::count);

        let install = |force| {
            let args = SkillArgs {
                install: vec![],
                dir: Some(dir.path().to_path_buf()),
                force,
            };
            skill(args, Output { json: false }).is_ok()
        };
        assert!(install(false));
        // The header has to stay first, or no client reads the skill.
        assert!(read().starts_with("---\nname: qarig\ndescription: "));
        assert_eq!(read().replacen(&format!("\n{MARK}\n"), "", 1), SKILL);

        put(&format!("an older text\r\n{MARK}\r\n"));
        refresh_file(&file).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(read(), installed_text());

        put("the user's own");
        refresh_file(&file).unwrap_or_else(|e| panic!("{e}"));
        assert!(!install(false));
        assert_eq!(read(), "the user's own");
        assert!(install(true));
        assert_eq!(read(), installed_text());
        assert_eq!(files().ok(), Some(1));
    }
}
