//! Saved prompts, run as `/name arguments`. Each is a Markdown file in the
//! project's `.llm-code/commands` or the user's own commands folder.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use regex::{Captures, Regex};

pub const PROJECT_FOLDER: &str = ".llm-code/commands";
pub const BUILT_IN: [&str; 16] = [
    "resume", "diff", "init", "model", "status", "info", "new", "reset", "think", "undo", "compact", "clear",
    "context", "help", "exit", "quit",
];
const MAX_SIZE: u64 = 64 * 1024;

static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$(ARGUMENTS|[1-9])\b").unwrap());

#[derive(Debug, Clone, PartialEq)]
pub struct Command {
    pub description: String,
    /// What to type after the name, such as `[file]`.
    pub hint: String,
    /// Comes from the project rather than the user's own folder.
    pub project: bool,
    prompt: String,
}

#[derive(Debug, Default)]
pub struct Commands {
    pub list: BTreeMap<String, Command>,
    /// Files that could not be used, and why.
    pub problems: Vec<String>,
}

/// Splits `/name arguments`. None for normal messages, including ones that
/// start with a path such as `/etc/hosts`.
pub fn split(line: &str) -> Option<(&str, &str)> {
    let rest = line.trim().strip_prefix('/')?;
    let (name, arguments) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    (!name.contains('/')).then_some((name, arguments.trim()))
}

impl Commands {
    /// Reads all commands. A project command replaces a personal one of the same name.
    pub fn load(project: &Path, personal: &Path) -> Self {
        let mut commands = Self::default();
        commands.add(personal, false);
        commands.add(&project.join(PROJECT_FOLDER), true);
        commands
    }

    fn add(&mut self, folder: &Path, project: bool) {
        let mut paths: Vec<_> = fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).collect();
        paths.retain(|p| p.extension().is_some_and(|e| e == "md"));
        paths.sort();
        for path in paths {
            let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            match read(&path, &name) {
                Ok((description, hint, prompt)) => {
                    self.list.insert(name, Command { description, hint, project, prompt });
                }
                Err(e) => self.problems.push(format!("{} was skipped: {e}", path.display())),
            }
        }
    }

    /// The prompt for `/name arguments`, or a message saying what is available.
    pub fn prompt(&self, name: &str, arguments: &str) -> Result<String, String> {
        if let Some(command) = self.list.get(name) {
            return Ok(command.fill(arguments));
        }
        let mut message = format!("Unknown command /{name}.");
        if !self.list.is_empty() {
            message.push_str(&format!("\n{}", self.describe()));
        }
        for problem in &self.problems {
            message.push_str(&format!("\n{problem}"));
        }
        Err(message)
    }

    /// One line per command, for `/help`.
    pub fn describe(&self) -> String {
        let usage = |name: &str, c: &Command| format!("/{name} {}", c.hint).trim_end().to_string();
        let width = self.list.iter().map(|(n, c)| usage(n, c).chars().count()).max().unwrap_or(0).clamp(14, 30);
        let lines = self.list.iter().map(|(name, c)| {
            let from = if c.project { "project" } else { "personal" };
            format!("{:width$}  {} ({from})", usage(name, c), c.description)
        });
        lines.collect::<Vec<_>>().join("\n")
    }
}

impl Command {
    /// Puts the arguments in place of `$ARGUMENTS` and `$1` to `$9`, or at the
    /// end if the prompt has no place for them.
    fn fill(&self, arguments: &str) -> String {
        if !PLACEHOLDER.is_match(&self.prompt) {
            return if arguments.is_empty() { self.prompt.clone() } else { format!("{}\n\n{arguments}", self.prompt) };
        }
        let words = words(arguments);
        // One pass, so a placeholder inside an argument stays as typed.
        let filled = PLACEHOLDER.replace_all(&self.prompt, |c: &Captures| match c[1].parse::<usize>() {
            Ok(n) => words.get(n - 1).cloned().unwrap_or_default(),
            Err(_) => arguments.to_string(),
        });
        filled.trim().to_string()
    }
}

/// Splits on spaces, keeping "quoted parts" together.
fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let (mut quoted, mut started) = (false, false);
    for c in text.chars() {
        if c == '"' {
            quoted = !quoted;
            started = true;
        } else if c.is_whitespace() && !quoted {
            if started {
                words.push(std::mem::take(&mut word));
            }
            started = false;
        } else {
            word.push(c);
            started = true;
        }
    }
    if started {
        words.push(word);
    }
    words
}

fn read(path: &Path, name: &str) -> Result<(String, String, String), String> {
    if BUILT_IN.contains(&name) {
        return Err(format!("/{name} is a built-in command. Rename the file."));
    }
    if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_') {
        return Err("the name may only contain letters, numbers, - and _.".into());
    }
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > MAX_SIZE {
        return Err("it is not a file, or is larger than 64 KB.".into());
    }
    let text = fs::read_to_string(path).map_err(|e| e.to_string())?.replace("\r\n", "\n");
    let text = text.trim_start_matches('\u{feff}');
    let (settings, prompt) = match text.strip_prefix("---\n").and_then(|t| t.split_once("\n---")) {
        Some((settings, rest)) if rest.is_empty() || rest.starts_with('\n') => (settings, rest),
        _ => ("", text),
    };
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err("it has no prompt.".into());
    }
    let setting = |key: &str| {
        let line = settings.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim() == key);
        line.map(|(_, v)| v.trim().trim_matches(['"', '\'']).to_string())
    };
    let first = prompt.lines().next().unwrap_or("").trim_start_matches(['#', ' ']);
    let description = setting("description").filter(|d| !d.is_empty());
    let description = description.unwrap_or_else(|| crate::text::clip(first, 60));
    Ok((description, setting("argument-hint").unwrap_or_default(), prompt.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(prompt: &str, arguments: &str) -> String {
        let prompt = prompt.to_string();
        Command { description: String::new(), hint: String::new(), project: true, prompt }.fill(arguments)
    }

    #[test]
    fn splits_commands_but_not_paths() {
        assert_eq!(split("/review  a b "), Some(("review", "a b")));
        assert_eq!(split("/review\na"), Some(("review", "a")));
        assert_eq!(split("/etc/hosts is wrong"), None);
        assert_eq!(split("fix it"), None);
    }

    #[test]
    fn fills_in_arguments() {
        assert_eq!(fill("Fix $ARGUMENTS now", "a \"b c\""), "Fix a \"b c\" now");
        assert_eq!(fill("$2 then $1, $3", "a \"b c\""), "b c then a,");
        assert_eq!(fill("$1 and $2", "$2 x"), "$2 and x");
        assert_eq!(fill("Costs $100", "x"), "Costs $100\n\nx");
        assert_eq!(fill("Review it", ""), "Review it");
    }

    #[test]
    fn loads_files_and_explains_bad_ones() {
        let dir = tempfile::tempdir().unwrap();
        let (mine, project) = (dir.path().join("mine"), dir.path().join("p"));
        let theirs = project.join(PROJECT_FOLDER);
        fs::create_dir_all(&mine).unwrap();
        fs::create_dir_all(&theirs).unwrap();
        fs::write(mine.join("plain.md"), "# Explain the code\nmore").unwrap();
        fs::write(mine.join("both.md"), "mine").unwrap();
        let front = "---\r\ndescription: \"Does: both\"\r\nargument-hint: [file]\r\nmodel: x\r\n---\r\n\r\ntheirs\r\n";
        fs::write(theirs.join("both.md"), front).unwrap();
        fs::write(theirs.join("help.md"), "x").unwrap();
        fs::write(theirs.join("a b.md"), "x").unwrap();
        fs::write(theirs.join("empty.md"), "---\ndescription: x\n---\n").unwrap();
        fs::write(theirs.join("binary.md"), [0xff, 0xfe]).unwrap();
        fs::write(theirs.join("notes.txt"), "x").unwrap();

        let c = Commands::load(&project, &mine);
        assert_eq!(c.list.keys().collect::<Vec<_>>(), ["both", "plain"]);
        assert_eq!(c.prompt("both", "").unwrap(), "theirs");
        assert_eq!(c.problems.len(), 4, "{:?}", c.problems);
        let expected = "/both [file]    Does: both (project)\n/plain          Explain the code (personal)";
        assert_eq!(c.describe(), expected);
        let unknown = c.prompt("nope", "").unwrap_err();
        assert!(unknown.contains("/both") && unknown.contains("built-in"), "{unknown}");
        assert!(Commands::load(&dir.path().join("none"), &dir.path().join("none")).list.is_empty());
    }

    #[test]
    fn a_rule_in_the_text_is_not_settings() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.md"), "First\n---\nSecond").unwrap();
        let c = Commands::load(Path::new("/none"), dir.path());
        assert_eq!(c.prompt("a", "").unwrap(), "First\n---\nSecond");
    }
}
