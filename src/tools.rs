//! What each tool does. Anything that changes the machine is split in two:
//! `prepare` describes the change, and `commit` makes it after approval.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ignore::WalkBuilder;
use regex::{Regex, RegexBuilder};
use similar::TextDiff;

use crate::command::{self, End};
use crate::condense::condense;
use crate::request::Request;
use crate::text::{HeadTail, clean, clip};
use crate::{edit, scope};

const MAX_FILE: u64 = 10 * 1024 * 1024;

pub struct Toolbox {
    root: PathBuf,
    timeout: Duration,
    /// Longest result given to the model, in bytes.
    cap: usize,
    interrupt: &'static AtomicBool,
    /// Contents of files as the model last saw them.
    seen: HashMap<PathBuf, String>,
    /// File changes made so far, grouped by request, for `undo`.
    changes: Vec<Vec<Change>>,
}

struct Change {
    path: PathBuf,
    shown: String,
    before: Option<String>,
    after: String,
}

#[derive(Debug)]
pub enum Prepared {
    /// Finished: a summary for the user and the result for the model.
    Done {
        summary: String,
        result: String,
    },
    NeedsApproval(Pending),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Pending {
    Write { path: PathBuf, shown: String, before: Option<String>, after: String },
    Run { command: String },
}

impl Toolbox {
    /// `root` must be canonical.
    pub fn new(root: PathBuf, timeout: Duration, interrupt: &'static AtomicBool) -> Self {
        Self { root, timeout, cap: 6_000, interrupt, seen: HashMap::new(), changes: Vec::new() }
    }

    /// Limits results to a share of a context of `tokens`.
    pub fn fit_context(&mut self, tokens: usize) {
        self.cap = (tokens * 3 / 4).clamp(1_000, 30_000);
    }

    pub fn forget(&mut self) {
        self.seen.clear();
    }

    pub fn prepare(&mut self, request: Request) -> Result<Prepared, String> {
        match request {
            Request::Read { path, start_line, limit } => self.read(&path, start_line, limit),
            Request::Search { query, path } => self.search(&query, &path),
            Request::Edit { path, old_text, new_text } => {
                let full = scope::resolve(&self.root, &path)?;
                let shown = scope::relative(&self.root, &full);
                let before = self.open(&full, &shown)?;
                if self.seen.get(&full).is_some_and(|s| *s != before) {
                    return Err(format!("{shown} changed since you read it. Read it again, then edit."));
                }
                let after = edit::apply(&before, &old_text, &new_text)?;
                if after == before {
                    return Err("That edit would not change the file.".into());
                }
                Ok(Prepared::NeedsApproval(Pending::Write { path: full, shown, before: Some(before), after }))
            }
            Request::Write { path, content } => {
                let full = scope::resolve(&self.root, &path)?;
                let shown = scope::relative(&self.root, &full);
                let before = if full.exists() { Some(load(&full, &shown)?) } else { None };
                if let Some(now) = &before {
                    match self.seen.get(&full) {
                        Some(s) if s == now => {}
                        _ => {
                            return Err(format!(
                                "{shown} already exists. Read it first, or use edit_file to change part of it."
                            ));
                        }
                    }
                    if *now == content {
                        return Err(format!("{shown} already has exactly that content."));
                    }
                }
                Ok(Prepared::NeedsApproval(Pending::Write { path: full, shown, before, after: content }))
            }
            Request::Run { command } => Ok(Prepared::NeedsApproval(Pending::Run { command })),
        }
    }

    /// Starts a new group of changes for `undo`.
    pub fn next_request(&mut self) {
        if self.changes.last().is_none_or(|c| !c.is_empty()) {
            self.changes.push(Vec::new());
        }
    }

    /// Reverses the file changes of the last request that made any: all of them,
    /// or none if a file has changed since. Returns each file and what was done.
    pub fn undo(&mut self) -> Result<Vec<(String, String)>, String> {
        while self.changes.last().is_some_and(Vec::is_empty) {
            self.changes.pop();
        }
        let request = self.changes.last().ok_or("Nothing to undo.")?;
        // A file edited more than once goes back to how it was before the first edit.
        let mut files: Vec<(&Change, &Change)> = Vec::new();
        for change in request {
            match files.iter_mut().find(|(first, _)| first.path == change.path) {
                Some((_, last)) => *last = change,
                None => files.push((change, change)),
            }
        }
        for (_, last) in &files {
            if !load(&last.path, &last.shown).is_ok_and(|now| now == last.after) {
                return Err(format!("{} has changed since that edit, so nothing was undone.", last.shown));
            }
        }
        let mut done = Vec::new();
        for (first, _) in files {
            let shown = &first.shown;
            let result = match &first.before {
                Some(text) => save(&first.path, text).map(|()| format!("Restored {shown}")),
                None => {
                    fs::remove_file(&first.path).map(|()| format!("Deleted {shown}, which that request had created"))
                }
            };
            self.seen.remove(&first.path);
            done.push((shown.clone(), result.map_err(|e| format!("Could not undo {shown}: {e}"))?));
        }
        self.changes.pop();
        Ok(done)
    }

    /// Makes an approved change. Returns a summary and the result for the model.
    pub fn commit(&mut self, pending: Pending) -> Result<(String, String), String> {
        match pending {
            Pending::Write { path, shown, before, after } => {
                let now = if path.symlink_metadata().is_ok() { Some(load(&path, &shown)?) } else { None };
                if now != before {
                    return Err(format!("{shown} changed while waiting for approval. Read it again."));
                }
                save(&path, &after).map_err(|e| format!("Could not write {shown}: {e}"))?;
                self.seen.insert(path.clone(), after.clone());
                let verb = if before.is_some() { "Updated" } else { "Created" };
                if self.changes.is_empty() {
                    self.changes.push(Vec::new());
                }
                if let Some(request) = self.changes.last_mut() {
                    request.push(Change { path, shown: shown.clone(), before, after });
                }
                Ok((format!("{verb} {shown}"), format!("{verb} {shown}.")))
            }
            Pending::Run { command } => {
                // Capture more than is passed on, as routine lines are left out first.
                let out = command::run(&command, &self.root, self.timeout, self.cap * 8, self.interrupt)
                    .map_err(|e| format!("Could not start the command: {e}"))?;
                let end = match out.end {
                    End::Exit(0) => "Command succeeded (exit code 0).".to_string(),
                    End::Exit(n) => format!("Command failed (exit code {n})."),
                    End::Signal(n) => format!("Command was killed by signal {n}."),
                    End::TimedOut => {
                        format!("Command was stopped after {} seconds without finishing.", self.timeout.as_secs())
                    }
                    End::Interrupted => "Command was stopped by the user.".to_string(),
                };
                let text = out.output.trim_end();
                let text = if text.is_empty() { "(no output)" } else { text };
                let mut short = HeadTail::new(self.cap);
                short.push(condense(text).as_bytes());
                Ok((format!("{text}\n{end}"), format!("{end}\n{}", short.finish())))
            }
        }
    }

    fn read(&mut self, path: &str, start_line: usize, limit: Option<usize>) -> Result<Prepared, String> {
        let full = scope::resolve(&self.root, path)?;
        let shown = scope::relative(&self.root, &full);
        if full.is_dir() {
            return self.list(&full, &shown);
        }
        let text = self.open(&full, &shown)?;
        let lines: Vec<&str> = text.lines().collect();
        let total = lines.len();
        self.seen.insert(full, text.clone());
        if total == 0 {
            return Ok(done(format!("read {shown} (empty)"), "(the file is empty)".into()));
        }
        if start_line > total {
            return Err(format!("{shown} has only {total} lines."));
        }
        let mut out = String::new();
        let mut last = start_line;
        for (i, line) in lines.iter().enumerate().skip(start_line - 1).take(limit.unwrap_or(total)) {
            let line = format!("{}\t{}\n", i + 1, clip(line, 1_000));
            if !out.is_empty() && out.len() + line.len() > self.cap {
                break;
            }
            out.push_str(&line);
            last = i + 1;
        }
        let range = if start_line == 1 && last == total {
            format!("{total} lines")
        } else {
            let _ = write!(out, "(lines {start_line}-{last} of {total}");
            if last < total {
                let _ = write!(out, "; for more use start_line={}", last + 1);
            }
            out.push(')');
            format!("lines {start_line}-{last} of {total}")
        };
        Ok(done(format!("read {shown} ({range})"), out))
    }

    /// Loads a file, suggesting the likely one if it does not exist.
    fn open(&self, full: &Path, shown: &str) -> Result<String, String> {
        if full.exists() {
            return load(full, shown);
        }
        let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        let wanted = name(full);
        let files = walk(&self.root).build().flatten().take(5_000);
        let best = files
            .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            .map(|e| (TextDiff::from_chars(wanted.as_str(), name(e.path()).as_str()).ratio(), e.into_path()))
            .filter(|(score, _)| *score >= 0.7)
            .max_by(|a, b| a.0.total_cmp(&b.0));
        Err(match best {
            Some((_, path)) => format!("{shown} does not exist. Did you mean {}?", scope::relative(&self.root, &path)),
            None => format!("{shown} does not exist. Use search to find the right path."),
        })
    }

    fn list(&self, full: &Path, shown: &str) -> Result<Prepared, String> {
        let mut names = Vec::new();
        for entry in walk(full).max_depth(Some(1)).build().skip(1).flatten() {
            let slash = if entry.path().is_dir() { "/" } else { "" };
            names.push(format!("{}{slash}", entry.file_name().display()));
        }
        names.sort();
        let count = names.len();
        let result = if count == 0 { "(empty folder)".into() } else { self.join(&names) };
        Ok(done(format!("list {shown} ({count} items)"), result))
    }

    fn search(&self, query: &str, path: &str) -> Result<Prepared, String> {
        let full = scope::resolve(&self.root, path)?;
        if !full.exists() {
            return Err(format!("{path} does not exist."));
        }
        let query = query.trim();
        let by_name = query.is_empty() || (query.contains('*') && Regex::new(query).is_err());
        let name_glob = query.contains('*').then(|| {
            let any = regex::escape(query.trim_start_matches("**/")).replace(r"\*\*/", ".*").replace(r"\*", ".*");
            RegexBuilder::new(&format!("(^|/){any}$")).case_insensitive(true).build()
        });
        let name_glob = name_glob.and_then(Result::ok);
        let ignore_case = !query.chars().any(char::is_uppercase);
        let build = |p: &str| RegexBuilder::new(p).case_insensitive(ignore_case).build();
        let pattern = build(query).or_else(|_| build(&regex::escape(query))).map_err(|e| e.to_string())?;

        let (mut names, mut matches) = (Vec::new(), Vec::new());
        let enough = self.cap / 20;
        for entry in walk(&full).build().flatten() {
            if self.interrupt.load(Ordering::Relaxed) {
                return Err("Search was stopped by the user.".into());
            }
            if names.len() + matches.len() > enough {
                break;
            }
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let shown = scope::relative(&self.root, entry.path());
            let named = match &name_glob {
                Some(glob) => glob.is_match(&shown),
                None => pattern.is_match(&shown),
            };
            if named {
                names.push(shown.clone());
            }
            if by_name {
                continue;
            }
            let Ok(text) = load(entry.path(), &shown) else { continue };
            for (i, line) in text.lines().enumerate().filter(|(_, l)| pattern.is_match(l)).take(20) {
                matches.push(format!("{shown}:{}: {}", i + 1, clip(line.trim(), 200)));
            }
        }
        let summary = format!("search \"{query}\" ({} files by name, {} lines)", names.len(), matches.len());
        let mut result = String::new();
        if !names.is_empty() {
            names.sort();
            let _ = writeln!(result, "Files with a matching name:\n{}", self.join(&names));
        }
        if !matches.is_empty() {
            let _ = write!(result, "Matching lines:\n{}", self.join(&matches));
        }
        if result.is_empty() {
            result = format!("Nothing found for \"{query}\".");
            if query.contains(' ') {
                result.push_str(" Try a single word.");
            }
        }
        Ok(done(summary, result))
    }

    fn join(&self, items: &[String]) -> String {
        let mut out = String::new();
        for (i, item) in items.iter().enumerate() {
            if out.len() + item.len() > self.cap / 2 {
                let _ = writeln!(out, "(more results not shown: {})", items.len() - i);
                break;
            }
            let _ = writeln!(out, "{item}");
        }
        out
    }
}

fn done(summary: String, result: String) -> Prepared {
    Prepared::Done { summary, result: clean(&result) }
}

/// A short list of project files, so the model starts from real names.
pub fn overview(root: &Path) -> String {
    let mut out = String::new();
    let entries = walk(root).max_depth(Some(4)).build().flatten().take(500);
    for entry in entries.filter(|e| e.file_type().is_some_and(|t| t.is_file())) {
        let name = clean(&scope::relative(root, entry.path()));
        if out.len() + name.len() > 800 {
            out.push_str("(more files not listed)\n");
            break;
        }
        let _ = writeln!(out, "{name}");
    }
    out
}

/// The project's files for completion. Limited, so that Tab stays quick.
pub fn files(root: &Path) -> Vec<String> {
    let entries = walk(root).build().flatten().take(20_000);
    let files = entries.filter(|e| e.file_type().is_some_and(|t| t.is_file()));
    let names = files.map(|e| scope::relative(root, e.path()));
    // Names that cannot be typed as a mention.
    names.filter(|n| !n.contains('"') && !n.contains(char::is_control)).collect()
}

/// Respects .gitignore even outside a git repository; shows dotfiles but not .git.
fn walk(path: &Path) -> WalkBuilder {
    let mut walk = WalkBuilder::new(path);
    walk.hidden(false)
        .require_git(false)
        .sort_by_file_name(|a, b| a.cmp(b))
        .filter_entry(|e| e.depth() == 0 || e.file_name() != ".git");
    walk
}

fn load(path: &Path, shown: &str) -> Result<String, String> {
    let meta = fs::metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("{shown} does not exist. Use search to find the right path."),
        _ => format!("Could not read {shown}: {e}"),
    })?;
    if !meta.is_file() {
        return Err(format!("{shown} is not a regular file."));
    }
    if meta.len() > MAX_FILE {
        return Err(format!("{shown} is too large to open."));
    }
    let bytes = fs::read(path).map_err(|e| format!("Could not read {shown}: {e}"))?;
    if bytes.contains(&0) {
        return Err(format!("{shown} is not a text file."));
    }
    String::from_utf8(bytes).map_err(|_| format!("{shown} is not a UTF-8 text file."))
}

/// Writes through a temporary file, so a failure cannot leave half a file.
fn save(path: &Path, content: &str) -> std::io::Result<()> {
    let folder = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(folder)?;
    let temp = folder.join(format!(".llm-code-{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = fs::File::create_new(&temp)?;
        file.write_all(content.as_bytes())?;
        if let Ok(meta) = fs::metadata(path) {
            file.set_permissions(meta.permissions())?;
        }
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    static NEVER: AtomicBool = AtomicBool::new(false);

    fn setup(files: &[(&str, &str)]) -> (tempfile::TempDir, Toolbox) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for (name, text) in files {
            let p = root.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        (dir, Toolbox::new(root, Duration::from_secs(5), &NEVER))
    }
    fn read(t: &mut Toolbox, path: &str, start_line: usize) -> Result<String, String> {
        match t.prepare(Request::Read { path: path.into(), start_line, limit: None })? {
            Prepared::Done { result, .. } => Ok(result),
            other => panic!("{other:?}"),
        }
    }
    fn search(t: &mut Toolbox, query: &str) -> String {
        match t.prepare(Request::Search { query: query.into(), path: ".".into() }).unwrap() {
            Prepared::Done { result, .. } => result,
            other => panic!("{other:?}"),
        }
    }
    fn edit(path: &str, old: &str, new: &str) -> Request {
        Request::Edit { path: path.into(), old_text: old.into(), new_text: new.into() }
    }
    fn pending(p: Result<Prepared, String>) -> Pending {
        match p.unwrap() {
            Prepared::NeedsApproval(p) => p,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn long_files_are_read_in_parts() {
        let text: String = (1..=1000).map(|i| format!("line {i}\n")).collect();
        let (_d, mut t) = setup(&[("a.txt", &text), ("empty", ""), ("bin", "a\0b")]);
        let first = read(&mut t, "a.txt", 1).unwrap();
        assert!(first.starts_with("1\tline 1\n") && first.len() < 6_200);
        let next: usize = first.rsplit_once("start_line=").unwrap().1.trim_end_matches(')').parse().unwrap();
        assert!(read(&mut t, "a.txt", next).unwrap().starts_with(&format!("{next}\tline {next}\n")));
        let part = Request::Read { path: "a.txt".into(), start_line: 5, limit: Some(2) };
        let Ok(Prepared::Done { result, .. }) = t.prepare(part) else { panic!() };
        assert_eq!(result, "5\tline 5\n6\tline 6\n(lines 5-6 of 1000; for more use start_line=7)");
        assert!(read(&mut t, "a.txt", 2000).unwrap_err().contains("1000 lines"));
        assert!(read(&mut t, "empty", 1).unwrap().contains("empty"));
        assert!(read(&mut t, "bin", 1).is_err());
        assert!(read(&mut t, "none", 1).unwrap_err().contains("does not exist"));
        for wrong in [".a.txt", "src/a.txt", "a.text"] {
            assert!(read(&mut t, wrong, 1).unwrap_err().contains("Did you mean a.txt?"), "{wrong}");
        }
        assert_eq!(read(&mut t, ".", 1).unwrap(), "a.txt\nbin\nempty\n");
    }

    #[test]
    fn search_finds_names_and_text() {
        let (_d, mut t) = setup(&[
            (".gitignore", "out/\n"),
            ("out/x.rs", "needle"),
            ("src/main.rs", "fn main() {\n    needle(1);\n}\n"),
            ("src/needle.txt", "nothing"),
        ]);
        let r = search(&mut t, "needle");
        assert!(r.contains("src/needle.txt") && r.contains("src/main.rs:2: needle(1);"), "{r}");
        assert!(!r.contains("out/"), "{r}");
        assert!(search(&mut t, "*.rs").contains("src/main.rs"));
        assert!(search(&mut t, "src/**/*.rs").contains("src/main.rs"));
        assert!(search(&mut t, "needle(").contains("main.rs:2")); // invalid as a regex
        assert!(search(&mut t, "absent").contains("Nothing found"));
    }

    #[test]
    fn edit_waits_for_commit_and_keeps_permissions() {
        let (d, mut t) = setup(&[("run.sh", "echo a\n")]);
        let file = d.path().join("run.sh");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        read(&mut t, "run.sh", 1).unwrap();
        let p = pending(t.prepare(edit("run.sh", "echo a", "echo b")));
        assert_eq!(fs::read_to_string(&file).unwrap(), "echo a\n");
        t.commit(p).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "echo b\n");
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o755);
        pending(t.prepare(edit("run.sh", "echo b", "echo c"))); // our own edit is not "stale"
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 1); // no temporary file left
    }

    #[test]
    fn outside_changes_are_not_overwritten() {
        let (d, mut t) = setup(&[("a", "one\n")]);
        read(&mut t, "a", 1).unwrap();
        let p = pending(t.prepare(edit("a", "one", "two")));
        fs::write(d.path().join("a"), "one\nmine\n").unwrap();
        assert!(t.commit(p).unwrap_err().contains("changed"));
        assert!(t.prepare(edit("a", "one", "two")).unwrap_err().contains("changed since"));
        assert_eq!(fs::read_to_string(d.path().join("a")).unwrap(), "one\nmine\n");
    }

    #[test]
    fn write_creates_but_does_not_blindly_replace() {
        let (d, mut t) = setup(&[("a", "one\n")]);
        let write = |p: &str| Request::Write { path: p.into(), content: "new\n".into() };
        let p = pending(t.prepare(write("deep/er/b")));
        t.commit(p).unwrap();
        assert_eq!(fs::read_to_string(d.path().join("deep/er/b")).unwrap(), "new\n");
        assert!(t.prepare(write("a")).unwrap_err().contains("already exists"));
        read(&mut t, "a", 1).unwrap();
        pending(t.prepare(write("a")));
        assert!(t.prepare(write("../x")).is_err());
    }

    #[test]
    fn command_results_state_success_or_failure() {
        let (_d, mut t) = setup(&[("a", "")]);
        let mut run = |c: &str| t.commit(Pending::Run { command: c.into() }).unwrap().1;
        assert_eq!(run("ls"), "Command succeeded (exit code 0).\na");
        assert_eq!(run("exit 2"), "Command failed (exit code 2).\n(no output)");
    }
}
