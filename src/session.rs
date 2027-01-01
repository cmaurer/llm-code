//! Saved conversations: one JSON Lines file each, readable only by the user.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::message::Message;

pub struct Session {
    /// The name of its file, without the extension.
    pub id: String,
    file: File,
}

impl Session {
    pub fn create(folder: &Path, project: &Path) -> io::Result<Self> {
        DirBuilder::new().recursive(true).mode(0o700).create(folder)?;
        let millis = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let id = format!("{millis:014}-{}", std::process::id());
        let path = folder.join(format!("{id}.jsonl"));
        let file = OpenOptions::new().append(true).create_new(true).mode(0o600).open(path)?;
        let mut session = Self { id, file };
        session.line(&json!({"project": project}))?;
        Ok(session)
    }

    pub fn append(&mut self, message: &Message) -> io::Result<()> {
        self.line(&serde_json::to_value(message)?)
    }

    /// Records that `messages` replace everything before. One line, so that a
    /// crash leaves either the old conversation or the new one.
    pub fn compacted(&mut self, messages: &[Message]) -> io::Result<()> {
        self.line(&json!({"compacted": messages}))
    }

    fn line(&mut self, value: &Value) -> io::Result<()> {
        self.file.write_all(format!("{value}\n").as_bytes())
    }

    /// Reopens the conversation that was used last in `project`.
    pub fn latest(folder: &Path, project: &Path) -> io::Result<Option<(Self, Vec<Message>)>> {
        match list(folder, project, 1)?.first() {
            Some(saved) => Self::open(saved).map(Some),
            None => Ok(None),
        }
    }

    pub fn open(saved: &Saved) -> io::Result<(Self, Vec<Message>)> {
        let text = String::from_utf8_lossy(&fs::read(&saved.path)?).into_owned();
        let mut messages = Vec::new();
        // A line cut short by a crash is skipped.
        for value in text.lines().skip(1).filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
            if let Some(kept) = value.get("compacted") {
                messages = serde_json::from_value(kept.clone()).unwrap_or_default();
            } else {
                messages.extend(serde_json::from_value::<Message>(value).ok());
            }
        }
        let mut session = Self { id: saved.id.clone(), file: OpenOptions::new().append(true).open(&saved.path)? };
        if !text.ends_with('\n') {
            session.file.write_all(b"\n")?;
        }
        Ok((session, complete(messages)))
    }
}

/// A saved conversation that can be continued.
#[derive(Debug, Clone)]
pub struct Saved {
    pub id: String,
    /// What the user asked first.
    pub first: String,
    pub requests: usize,
    pub used: SystemTime,
    path: PathBuf,
}

/// The conversations held in `project`, last used first, at most `limit`.
pub fn list(folder: &Path, project: &Path, limit: usize) -> io::Result<Vec<Saved>> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort_by(|a, b| b.cmp(a));
    let mut found = Vec::new();
    for (used, path) in files {
        if found.len() == limit {
            break;
        }
        let text = String::from_utf8_lossy(&fs::read(&path)?).into_owned();
        let mut lines = text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok());
        if lines.next().unwrap_or_default()["project"] != json!(project) {
            continue;
        }
        let asked: Vec<String> = lines
            .filter(|m| m["role"] == "user" && !m["content"].as_str().is_some_and(crate::compact::is_own_command))
            .filter_map(|m| m["content"].as_str().map(String::from))
            .collect();
        let id = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let first = asked.first().cloned().unwrap_or_default();
        found.push(Saved { id, first, requests: asked.len(), used, path });
    }
    Ok(found)
}

/// One numbered line for each conversation.
pub fn describe(list: &[Saved]) -> String {
    let lines = list.iter().enumerate().map(|(i, s)| {
        let seconds = s.used.elapsed().map_or(0, |d| d.as_secs());
        let (n, unit) = match seconds {
            0..60 => (0, ""),
            60..3600 => (seconds / 60, "minute"),
            3600..86_400 => (seconds / 3600, "hour"),
            _ => (seconds / 86_400, "day"),
        };
        let many = |n: u64| if n == 1 { "" } else { "s" };
        let when = if n == 0 { "just now".to_string() } else { format!("{n} {unit}{} ago", many(n)) };
        let first = s.first.split_whitespace().collect::<Vec<_>>().join(" ");
        let (requests, s_) = (s.requests, many(s.requests as u64));
        format!("{:3}. {}  ({when}, {requests} request{s_})", i + 1, crate::text::clip(&first, 60))
    });
    lines.collect::<Vec<_>>().join("\n")
}

/// Finds a conversation by its number in the list, or by its ID.
pub fn find<'a>(list: &'a [Saved], wanted: &str) -> Option<&'a Saved> {
    let by_number = wanted.parse::<usize>().ok().and_then(|n| list.get(n.wrapping_sub(1)));
    by_number.or_else(|| list.iter().find(|s| s.id == wanted))
}

/// Answers tool calls that never got a result, as when the app was closed.
fn complete(messages: Vec<Message>) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::with_capacity(messages.len());
    let mut waiting: Vec<String> = Vec::new();
    for m in messages {
        if m.role == "tool" {
            if waiting.is_empty() {
                continue;
            }
            waiting.remove(0);
        } else {
            out.extend(waiting.drain(..).map(|n| Message::tool(&n, "No result: the app was closed.")));
            waiting = m.tool_calls.iter().map(|c| c.function.name.clone()).collect();
        }
        out.push(m);
    }
    out.extend(waiting.drain(..).map(|n| Message::tool(&n, "No result: the app was closed.")));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::ToolCall;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn saves_and_resumes_by_project() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("sessions");
        assert!(Session::latest(&folder, Path::new("/a")).unwrap().is_none());
        let mut s = Session::create(&folder, Path::new("/a")).unwrap();
        s.append(&Message::user("hi\nthere")).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let file = fs::read_dir(&folder).unwrap().next().unwrap().unwrap().path();
        assert_eq!((mode(&folder), mode(&file)), (0o700, 0o600));

        assert!(Session::latest(&folder, Path::new("/b")).unwrap().is_none());
        let (mut s, m) = Session::latest(&folder, Path::new("/a")).unwrap().unwrap();
        assert_eq!(m, [Message::user("hi\nthere")]);
        s.append(&Message::assistant("yo", vec![])).unwrap();
        assert_eq!(Session::latest(&folder, Path::new("/a")).unwrap().unwrap().1.len(), 2);
    }

    #[test]
    fn lists_conversations_last_used_first() {
        let dir = tempfile::tempdir().unwrap();
        let add = |project: &str, text: &str| {
            let mut s = Session::create(dir.path(), Path::new(project)).unwrap();
            s.append(&Message::user(text)).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
            s
        };
        let mut old = add("/a", "old\n one");
        add("/b", "other project");
        add("/a", "new");
        let all = || list(dir.path(), Path::new("/a"), 9).unwrap();
        assert_eq!(all().iter().map(|s| s.first.as_str()).collect::<Vec<_>>(), ["new", "old\n one"]);
        old.append(&Message::user("again")).unwrap();
        let now = all();
        assert!(describe(&now).starts_with("  1. old one  (just now, 2 requests)\n  2. new"), "{}", describe(&now));
        assert_eq!(find(&now, "2").unwrap().first, "new");
        assert_eq!(find(&now, &old.id).unwrap().requests, 2);
        assert!(find(&now, "3").is_none() && find(&now, "0").is_none());
        assert_eq!(Session::open(&now[0]).unwrap().1.len(), 2);
    }

    #[test]
    fn survives_a_crash_mid_write_and_mid_call() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Session::create(dir.path(), Path::new("/a")).unwrap();
        s.append(&Message::user("hi")).unwrap();
        let calls = vec![ToolCall::new("read_file", json!({})), ToolCall::new("search", json!({}))];
        s.append(&Message::assistant("", calls)).unwrap();
        s.append(&Message::tool("read_file", "x")).unwrap();
        s.file.write_all(b"{\"role\":\"to").unwrap();
        let (mut s, m) = Session::latest(dir.path(), Path::new("/a")).unwrap().unwrap();
        assert_eq!(m.len(), 4);
        assert_eq!(m[3].tool_name.as_deref(), Some("search"));
        s.append(&Message::user("next")).unwrap();
        let m = Session::latest(dir.path(), Path::new("/a")).unwrap().unwrap().1;
        assert_eq!((m.len(), m[4].content.as_str()), (5, "next"));
    }
}
