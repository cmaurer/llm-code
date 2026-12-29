//! Saved conversations: one JSON Lines file each, readable only by the user.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::message::Message;

pub struct Session {
    file: File,
}

impl Session {
    pub fn create(folder: &Path, project: &Path) -> io::Result<Self> {
        DirBuilder::new().recursive(true).mode(0o700).create(folder)?;
        let millis = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let path = folder.join(format!("{millis:014}-{}.jsonl", std::process::id()));
        let file = OpenOptions::new().append(true).create_new(true).mode(0o600).open(path)?;
        let mut session = Self { file };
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

    /// Reopens the newest conversation held in `project`.
    pub fn latest(folder: &Path, project: &Path) -> io::Result<Option<(Self, Vec<Message>)>> {
        let mut files: Vec<PathBuf> = match fs::read_dir(folder) {
            Ok(entries) => entries.flatten().map(|e| e.path()).collect(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        files.retain(|p| p.extension().is_some_and(|e| e == "jsonl"));
        files.sort();
        for path in files.iter().rev() {
            let text = String::from_utf8_lossy(&fs::read(path)?).into_owned();
            let mut lines = text.lines();
            let header: Value = lines.next().and_then(|l| serde_json::from_str(l).ok()).unwrap_or_default();
            if header["project"] != json!(project) {
                continue;
            }
            // A line cut short by a crash is skipped.
            let mut messages = Vec::new();
            for value in lines.filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
                if let Some(kept) = value.get("compacted") {
                    messages = serde_json::from_value(kept.clone()).unwrap_or_default();
                } else {
                    messages.extend(serde_json::from_value::<Message>(value).ok());
                }
            }
            let mut session = Self { file: OpenOptions::new().append(true).open(path)? };
            if !text.ends_with('\n') {
                session.file.write_all(b"\n")?;
            }
            return Ok(Some((session, complete(messages))));
        }
        Ok(None)
    }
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
