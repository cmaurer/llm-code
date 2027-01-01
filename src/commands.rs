//! Saved prompts, run as `/name arguments`: Claude Code's commands and skills,
//! and this app's own commands. Each is a Markdown file.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::{Captures, Regex};

use crate::text::clip;

pub const PROJECT_FOLDER: &str = ".llm-code/commands";
pub const PERSONAL_FOLDER: &str = ".config/llm-code/commands";
pub const BUILT_IN: [&str; 16] = [
    "resume", "diff", "init", "model", "status", "info", "new", "reset", "think", "undo", "compact", "clear",
    "context", "help", "exit", "quit",
];
const MAX_SIZE: u64 = 64 * 1024;
const MAX_DEPTH: usize = 4;

static PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\\*)\$(?:ARGUMENTS\b(?:\[(\d+)\])?|(\d+)\b|([A-Za-z_]\w*))").unwrap());
/// Text that Claude Code replaces with the output of a command.
static COMMAND_OUTPUT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)(?:^|\s)!`[^`\n]+`|^\s*```!").unwrap());

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Command {
    pub description: String,
    /// What to type after the name, such as `[file]`.
    pub hint: String,
    /// Comes from the project rather than the user's own folders.
    pub project: bool,
    prompt: String,
    /// Names for the arguments, in order.
    arguments: Vec<String>,
    /// For a skill, its folder. The name of the folder also runs it.
    folder: Option<PathBuf>,
}

#[derive(Debug, Default)]
pub struct Commands {
    pub list: BTreeMap<String, Command>,
    /// Files that could not be used, and why.
    pub problems: Vec<String>,
    project: PathBuf,
}

/// Splits `/name arguments`. None for normal messages, including ones that
/// start with a path such as `/etc/hosts`.
pub fn split(line: &str) -> Option<(&str, &str)> {
    let rest = line.trim().strip_prefix('/')?;
    let (name, arguments) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    (!name.contains('/')).then_some((name, arguments.trim()))
}

impl Commands {
    /// Reads all commands. Of the same name, a later one replaces an earlier
    /// one. As in Claude Code, skills win over commands, and personal ones over
    /// those of the project. This app's own folders win over Claude Code's, so
    /// there can be a version for small models.
    pub fn load(project: &Path, home: &Path) -> Self {
        let mut commands = Self { project: project.to_path_buf(), ..Default::default() };
        // The project's folders up to the top of its repository, the closest last.
        let mut folders = vec![project];
        if let Some(depth) = project.ancestors().position(|f| f.join(".git").exists()) {
            folders = project.ancestors().take(depth + 1).collect();
        }
        folders.retain(|f| f.canonicalize().ok() != home.canonicalize().ok());
        folders.reverse();
        for folder in &folders {
            commands.add_files(&folder.join(".claude/commands"), "", true);
        }
        commands.add_files(&home.join(".claude/commands"), "", false);
        for folder in &folders {
            commands.add_skills(&folder.join(".claude/skills"), true);
        }
        commands.add_skills(&home.join(".claude/skills"), false);
        commands.add_files(&project.join(PROJECT_FOLDER), "", true);
        commands.add_files(&home.join(PERSONAL_FOLDER), "", false);
        commands
    }

    /// Adds the files in a folder. Those in a folder inside it are named `folder:file`.
    fn add_files(&mut self, folder: &Path, prefix: &str, project: bool) {
        for path in entries(folder) {
            let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            if path.is_dir() {
                if prefix.matches(':').count() < MAX_DEPTH {
                    self.add_files(&path, &format!("{prefix}{stem}:"), project);
                }
            } else if path.extension().is_some_and(|e| e == "md") {
                self.add(&path, format!("{prefix}{stem}"), None, project);
            }
        }
    }

    fn add_skills(&mut self, folder: &Path, project: bool) {
        for path in entries(folder) {
            let file = path.join("SKILL.md");
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            if file.exists() && !name.eq_ignore_ascii_case("synced") {
                self.add(&file, name, Some(path), project);
            }
        }
    }

    fn add(&mut self, path: &Path, name: String, folder: Option<PathBuf>, project: bool) {
        match read(path, name, folder, project) {
            Ok(Some((name, command))) => {
                self.list.insert(name, command);
            }
            Ok(None) => {}
            Err(e) => self.problems.push(format!("{} was skipped: {e}", path.display())),
        }
    }

    /// The prompt for `/name arguments`, or a message saying what is available.
    pub fn prompt(&self, name: &str, arguments: &str) -> Result<String, String> {
        let by_folder = || self.list.values().find(|c| c.folder.as_ref().is_some_and(|f| f.ends_with(name)));
        if let Some(command) = self.list.get(name).or_else(by_folder) {
            if COMMAND_OUTPUT.is_match(&command.prompt) {
                return Err(format!(
                    "/{name} puts the output of a command in its prompt with !`...`, which is not supported here."
                ));
            }
            return Ok(command.fill(arguments, &self.project));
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
            format!("{:width$}  {} ({from})", usage(name, c), clip(&c.description, 80))
        });
        lines.collect::<Vec<_>>().join("\n")
    }
}

impl Command {
    /// Puts the arguments in place of `$ARGUMENTS`, `$0` for the first one and so
    /// on, and `$name`. If nothing takes them, they are added at the end.
    fn fill(&self, arguments: &str, project: &Path) -> String {
        let words = words(arguments);
        let mut used = false;
        // One pass, so a placeholder inside an argument stays as typed.
        let filled = PLACEHOLDER.replace_all(&self.prompt, |c: &Captures| {
            let slashes = &c[1];
            let token = &c[0][slashes.len()..];
            let value = if let Some(index) = c.get(2).or(c.get(3)) {
                // Without an argument, it stays as it is.
                index.as_str().parse::<usize>().ok().and_then(|n| words.get(n).cloned())
            } else if let Some(name) = c.get(4) {
                let position = self.arguments.iter().position(|a| a == name.as_str());
                match position {
                    Some(n) => Some(words.get(n).cloned().unwrap_or_default()),
                    // Not a placeholder, such as $HOME.
                    None => return c[0].to_string(),
                }
            } else {
                Some(arguments.to_string())
            };
            if slashes.len() == 1 {
                return token.to_string();
            }
            used |= value.is_some();
            format!("{slashes}{}", value.as_deref().unwrap_or(token))
        });
        let mut text = filled.replace("${CLAUDE_PROJECT_DIR}", &project.display().to_string());
        if let Some(folder) = &self.folder {
            let shown = crate::scope::relative(project, folder);
            text = text.replace("${CLAUDE_SKILL_DIR}", &shown);
            if entries(folder).len() > 1 {
                text = format!("Base directory for this skill: {shown}\n\n{text}");
            }
        }
        if !used && !arguments.is_empty() {
            text.push_str(&format!("\n\nARGUMENTS: {arguments}"));
        }
        text.trim().to_string()
    }
}

/// What is in a folder, sorted, without hidden files.
fn entries(folder: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<_> = fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).collect();
    paths.retain(|p| !p.file_name().unwrap_or_default().to_string_lossy().starts_with('.'));
    paths.sort();
    paths
}

/// Splits on spaces, keeping "quoted parts" together.
fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut started = false;
    for c in text.chars() {
        if quote == Some(c) {
            quote = None;
        } else if quote.is_none() && (c == '"' || c == '\'' && !started) {
            // A ' inside a word is an apostrophe.
            quote = Some(c);
            started = true;
        } else if c.is_whitespace() && quote.is_none() {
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

/// The settings at the top of a file. Values over several lines are joined.
fn fields(settings: &str) -> BTreeMap<String, String> {
    let mut fields: Vec<(String, String)> = Vec::new();
    for line in settings.lines().filter(|l| !l.trim_start().starts_with('#')) {
        if line.starts_with([' ', '\t', '-']) {
            if let Some((_, value)) = fields.last_mut() {
                value.push_str(&format!(" {}", line.trim()));
            }
        } else if let Some((key, value)) = line.split_once(':') {
            let value = value.trim();
            let block = value.starts_with(['>', '|']) && value.len() <= 2;
            fields.push((key.trim().into(), if block { String::new() } else { value.into() }));
        }
    }
    let plain = |v: String| v.trim().trim_matches(['"', '\'']).to_string();
    fields.into_iter().map(|(k, v)| (k, plain(v))).collect()
}

fn check_name(name: &str) -> Result<(), String> {
    if BUILT_IN.contains(&name) {
        return Err(format!("/{name} is a built-in command. Rename it."));
    }
    if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || "-_:.".contains(c)) {
        return Err("the name may only contain letters, numbers, -, _ and dots.".into());
    }
    Ok(())
}

/// Reads one file. None if it is not meant to be run by the user.
fn read(
    path: &Path,
    name: String,
    folder: Option<PathBuf>,
    project: bool,
) -> Result<Option<(String, Command)>, String> {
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
    let mut settings = fields(settings);
    let mut setting = |key: &str| settings.remove(key).filter(|v| !v.is_empty());
    if setting("user-invocable").is_some_and(|v| ["false", "no", "off", "0"].contains(&v.to_lowercase().as_str())) {
        return Ok(None);
    }
    let name = setting("name").filter(|n| folder.is_some() && check_name(n).is_ok()).unwrap_or(name);
    check_name(&name)?;
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err("it has no prompt.".into());
    }
    // Before version 0.7, $1 was the first argument in this app's own commands.
    let own = [PROJECT_FOLDER, PERSONAL_FOLDER].iter().any(|f| path.parent().is_some_and(|p| p.ends_with(f)));
    let has = |n: &str| {
        PLACEHOLDER.captures_iter(prompt).any(|c| c[1].len() != 1 && c.get(3).is_some_and(|m| m.as_str() == n))
    };
    if own && has("1") && !has("0") {
        return Err("it uses $1 but not $0. As in Claude Code, $0 is now the first argument and $1 the second.".into());
    }
    let first = prompt.lines().next().unwrap_or("").trim_start_matches(['#', ' ']);
    let arguments = setting("arguments").unwrap_or_default();
    let arguments = arguments.split(|c: char| c.is_whitespace() || "[],\"'".contains(c));
    let command = Command {
        description: setting("description").unwrap_or_else(|| clip(first, 60)),
        hint: setting("argument-hint").unwrap_or_default(),
        project,
        prompt: prompt.to_string(),
        arguments: arguments.filter(|a| !a.is_empty() && *a != "-").map(String::from).collect(),
        folder,
    };
    Ok(Some((name, command)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(prompt: &str, arguments: &str) -> String {
        let names = vec!["issue".into(), "branch".into()];
        Command { prompt: prompt.into(), arguments: names, ..Default::default() }.fill(arguments, Path::new("/p"))
    }

    /// Creates files in a folder that is both the home folder and, in `p`, the project.
    fn load(files: &[(&str, &str)]) -> (Commands, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("p")).unwrap();
        for (name, text) in files {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        (Commands::load(&dir.path().join("p"), dir.path()), dir)
    }

    #[test]
    fn splits_commands_but_not_paths() {
        assert_eq!(split("/review  a b "), Some(("review", "a b")));
        assert_eq!(split("/review\na"), Some(("review", "a")));
        assert_eq!(split("/etc/hosts is wrong"), None);
        assert_eq!(split("fix it"), None);
    }

    #[test]
    fn fills_in_arguments_like_claude_code() {
        for (prompt, arguments, want) in [
            ("Fix $ARGUMENTS now", "a \"b c\"", "Fix a \"b c\" now"),
            ("$1 then $0, $2", "a \"b c\"", "b c then a, $2"),
            ("$ARGUMENTS[1], $ARGUMENTS[0]", "a 'b c'", "b c, a"),
            ("$0 and $1", "$1 x", "$1 and x"),
            ("$0", "don't", "don't"),
            ("$issue on $branch in $HOME", "12", "12 on  in $HOME"),
            ("Costs \\$1.00 $0", "x y", "Costs $1.00 x"),
            ("fix-$issue-now", "12", "fix-12-now"),
            ("Costs $100", "x", "Costs $100\n\nARGUMENTS: x"),
            ("Review $0", "", "Review $0"),
            ("Review $ARGUMENTS", "", "Review"),
            ("in ${CLAUDE_PROJECT_DIR}/a", "", "in /p/a"),
        ] {
            assert_eq!(fill(prompt, arguments), want, "{prompt}");
        }
    }

    #[test]
    fn loads_files_and_explains_bad_ones() {
        let front = "---\r\ndescription: \"Does: both\"\r\nargument-hint: [file]\r\nmodel: x\r\n---\r\n\r\nboth\r\n";
        let (c, dir) = load(&[
            (".config/llm-code/commands/plain.md", "# Explain the code\nmore"),
            ("p/.llm-code/commands/both.md", front),
            ("p/.llm-code/commands/help.md", "x"),
            ("p/.llm-code/commands/a b.md", "x"),
            ("p/.llm-code/commands/empty.md", "---\ndescription: x\n---\n"),
            ("p/.llm-code/commands/old.md", "Read $1."),
            ("p/.llm-code/commands/notes.txt", "x"),
        ]);
        assert_eq!(c.list.keys().collect::<Vec<_>>(), ["both", "plain"]);
        assert_eq!(c.prompt("both", "").unwrap(), "both");
        assert_eq!(c.problems.len(), 4, "{:?}", c.problems);
        let expected = "/both [file]    Does: both (project)\n/plain          Explain the code (personal)";
        assert_eq!(c.describe(), expected);
        let unknown = c.prompt("old", "").unwrap_err();
        assert!(unknown.contains("/both") && unknown.contains("$0 is now the first"), "{unknown}");
        assert!(Commands::load(&dir.path().join("none"), &dir.path().join("none")).list.is_empty());
    }

    #[test]
    fn finds_the_commands_and_skills_of_claude_code() {
        let skill = "---\nname: dates\ndescription: >\n  Convert dates.\n  Also times.\narguments: [when]\n---\nConvert $when with ${CLAUDE_SKILL_DIR}/x.py";
        let (c, dir) = load(&[
            (".claude/skills/epoch/SKILL.md", skill),
            (".claude/skills/epoch/x.py", ""),
            (".claude/skills/hidden/SKILL.md", "---\nuser-invocable: false\n---\nx"),
            (".claude/skills/synced/SKILL.md", "x"),
            (".claude/skills/.trash/SKILL.md", "x"),
            ("p/.claude/commands/web/build.md", "Build $1"),
            ("p/.claude/commands/log.md", "See !`git log`"),
        ]);
        assert_eq!(c.list.keys().collect::<Vec<_>>(), ["dates", "log", "web:build"]);
        assert!(c.problems.is_empty(), "{:?}", c.problems);
        let folder = dir.path().join(".claude/skills/epoch").display().to_string();
        let want = format!("Base directory for this skill: {folder}\n\nConvert 5 with {folder}/x.py");
        assert_eq!((c.prompt("dates", "5"), c.prompt("epoch", "5")), (Ok(want.clone()), Ok(want)));
        assert_eq!(c.list["dates"].description, "Convert dates. Also times.");
        assert!(c.prompt("log", "").unwrap_err().contains("not supported"));
    }

    #[test]
    fn the_right_one_of_the_same_name_wins() {
        // From the weakest to the strongest.
        let order = [
            ("p/.claude/commands/x.md", "project command"),
            (".claude/commands/x.md", "personal command"),
            ("p/.claude/skills/x/SKILL.md", "project skill"),
            (".claude/skills/x/SKILL.md", "personal skill"),
            ("p/.llm-code/commands/x.md", "own project"),
            (".config/llm-code/commands/x.md", "own personal"),
        ];
        for n in 1..=order.len() {
            assert_eq!(load(&order[..n]).0.prompt("x", "").unwrap(), order[n - 1].1);
        }
        // Folders above count up to the top of the repository.
        let (_, dir) = load(&[("a/.git/HEAD", ""), ("a/.claude/commands/y.md", "y"), ("a/b/c.txt", "")]);
        assert!(Commands::load(&dir.path().join("a/b"), &dir.path().join("none")).list.contains_key("y"));
    }

    #[test]
    fn a_rule_in_the_text_is_not_settings() {
        let (c, _dir) = load(&[(".claude/commands/a.md", "First\n---\nSecond")]);
        assert_eq!(c.prompt("a", "").unwrap(), "First\n---\nSecond");
    }
}
