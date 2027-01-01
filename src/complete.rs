//! Tab completion for `@files` and `/commands`.

use std::path::PathBuf;
use std::sync::LazyLock;

use regex::Regex;
use rustyline::completion::{Completer, Pair};
use rustyline::{Context, Helper, Highlighter, Hinter, Validator};

use crate::commands::{BUILT_IN, Commands};
use crate::mentions;
use crate::tools;

/// The mention being typed at the end of the text.
static OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?:^|[\s(])(@(?:"[^"]*|[^\s"]*))$"#).unwrap());

#[derive(Helper, Highlighter, Hinter, Validator)]
pub struct Completion {
    pub project: PathBuf,
    /// The user's home folder, which has their own commands.
    pub home: PathBuf,
}

impl Completer for Completion {
    type Candidate = Pair;

    fn complete(&self, line: &str, pos: usize, _: &Context<'_>) -> rustyline::Result<(usize, Vec<Pair>)> {
        Ok(self.candidates(&line[..pos]))
    }
}

impl Completion {
    /// Where the completed word starts, and what it could become.
    fn candidates(&self, typed: &str) -> (usize, Vec<Pair>) {
        if let Some(open) = OPEN.captures(typed).and_then(|c| c.get(1)) {
            return (open.start(), self.files(open.as_str()));
        }
        if typed.starts_with('/') && !typed.contains(char::is_whitespace) {
            let own = Commands::load(&self.project, &self.home);
            let mut names: Vec<_> = BUILT_IN.iter().map(|n| format!("/{n}")).collect();
            names.extend(own.list.keys().map(|n| format!("/{n}")));
            names.retain(|n| n.starts_with(typed));
            names.sort();
            return (0, pairs(names));
        }
        (typed.len(), Vec::new())
    }

    fn files(&self, open: &str) -> Vec<Pair> {
        let typed = open.trim_start_matches('@').trim_start_matches('"');
        let files = tools::files(&self.project);
        let matching = |test: &dyn Fn(&str) -> bool| -> Vec<String> {
            files.iter().filter(|f| test(f)).map(|f| mentions::quote(f)).collect()
        };
        let found = matching(&|f| f.starts_with(typed));
        if !found.is_empty() {
            return pairs(found);
        }
        // `@main` finds src/main.rs.
        let found = matching(&|f| f.rsplit('/').next().is_some_and(|name| name.starts_with(typed)));
        if found.len() == 1 {
            return pairs(found);
        }
        // Only list these: their common start may not contain what was typed.
        found.into_iter().map(|display| Pair { display, replacement: open.to_string() }).collect()
    }
}

/// A single match gets a space after it, ready for the next word.
fn pairs(found: Vec<String>) -> Vec<Pair> {
    let end = if found.len() == 1 { " " } else { "" };
    found.into_iter().map(|f| Pair { replacement: format!("{f}{end}"), display: f }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn completes_files_and_commands() {
        let dir = tempfile::tempdir().unwrap();
        let commands = dir.path().join(".llm-code/commands");
        fs::create_dir_all(&commands).unwrap();
        fs::create_dir_all(dir.path().join("src/sub")).unwrap();
        for f in ["src/main.rs", "src/map.rs", "src/sub/map.rs", "my notes.md", "secret.log", ".gitignore"] {
            fs::write(dir.path().join(f), "*.log\n").unwrap();
        }
        fs::write(commands.join("review.md"), "x").unwrap();
        let c = Completion { project: dir.path().into(), home: dir.path().join("none") };
        let get = |typed: &str| {
            let (start, found) = c.candidates(typed);
            (start, found.into_iter().map(|p| p.replacement).collect::<Vec<_>>())
        };
        let one = |start: usize, text: &str| (start, vec![text.to_string()]);
        assert_eq!(get("see @src/mai"), one(4, "@src/main.rs "));
        assert_eq!(get("(@main"), one(1, "@src/main.rs "));
        assert_eq!(get("@my"), one(0, "@\"my notes.md\" "));
        assert_eq!(get("@\"my n"), one(0, "@\"my notes.md\" "));
        assert_eq!(get("@src/ma").1, ["@src/main.rs", "@src/map.rs"]);
        assert_eq!(get("@map").1, ["@map", "@map"]);
        assert_eq!(get("/rev"), one(0, "/review "));
        assert_eq!(get("/un"), one(0, "/undo "));
        for none in ["@secret", "me@src", "/review sr", "plain", "", "é"] {
            assert!(get(none).1.is_empty(), "{none}");
        }
    }
}
