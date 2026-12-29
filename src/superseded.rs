//! Clears tool results that a later result has made redundant: an older read of
//! the same lines of a file, or an older run of the same command.

use std::collections::HashMap;

use crate::message::Message;
use crate::request::{Request, parse};

const NOTE: &str = "[older result removed; there is a newer one below]";

#[derive(PartialEq, Eq, Hash)]
enum Source {
    File(String),
    Command(String),
}

/// The redundant results in `messages`, as positions, and the bytes they take.
pub fn find(messages: &[Message]) -> (Vec<usize>, usize) {
    let mut newer: HashMap<Source, Vec<(usize, usize)>> = HashMap::new();
    let mut found = Vec::new();
    for (i, source) in sources(messages).into_iter().rev() {
        let text = &messages[i].content;
        let lines = match &source {
            Source::File(_) => match numbered(text) {
                Some(lines) => lines,
                None => continue,
            },
            Source::Command(_) if text.starts_with("Command ") => (0, 0),
            Source::Command(_) => continue,
        };
        let seen = newer.entry(source).or_default();
        if seen.iter().any(|(first, last)| *first <= lines.0 && *last >= lines.1) {
            if text.len() > 2 * NOTE.len() {
                found.push(i);
            }
        } else {
            seen.push(lines);
        }
    }
    let bytes = found.iter().map(|i| messages[*i].content.len() - NOTE.len()).sum();
    (found, bytes)
}

pub fn clear(messages: &mut [Message], positions: &[usize]) {
    for i in positions {
        messages[*i].content = NOTE.into();
    }
}

/// Pairs each file or command result with where it came from, in order.
fn sources(messages: &[Message]) -> Vec<(usize, Source)> {
    let mut out = Vec::new();
    for (i, m) in messages.iter().enumerate() {
        for (n, call) in m.tool_calls.iter().enumerate() {
            let at = i + 1 + n;
            if messages.get(at).is_none_or(|r| r.role != "tool") {
                break;
            }
            match parse(&call.function.name, &call.function.arguments) {
                Ok(Request::Read { path, .. }) => {
                    out.push((at, Source::File(path.trim_start_matches("./").to_string())));
                }
                Ok(Request::Run { command }) => out.push((at, Source::Command(command))),
                _ => {}
            }
        }
    }
    out
}

/// The first and last line numbers in a `read_file` result.
fn numbered(text: &str) -> Option<(usize, usize)> {
    let mut numbers = text.lines().filter_map(|l| l.split_once('\t')?.0.parse().ok());
    let first = numbers.next()?;
    Some((first, numbers.next_back().unwrap_or(first)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::ToolCall;
    use serde_json::json;

    fn read(path: &str, from: usize, to: usize) -> [Message; 2] {
        let text: String = (from..=to).map(|n| format!("{n}\tsome line of code here\n")).collect();
        let call = ToolCall::new("read_file", json!({"path": path}));
        [Message::assistant("", vec![call]), Message::tool("read_file", text)]
    }
    fn run(command: &str, result: &str) -> [Message; 2] {
        let call = ToolCall::new("run_command", json!({"command": command}));
        [Message::assistant("", vec![call]), Message::tool("run_command", result.repeat(20))]
    }

    #[test]
    fn older_reads_of_the_same_lines_go() {
        let m = [read("a", 1, 50), read("b", 1, 50), read("./a", 1, 60), read("a", 20, 30)].concat();
        // The first read is covered by the third. The last one is newest, so it stays.
        assert_eq!(find(&m).0, [1]);
        let parts = [read("a", 1, 50), read("a", 51, 90)].concat();
        assert!(find(&parts).0.is_empty());
    }

    #[test]
    fn older_runs_of_the_same_command_go() {
        let mut m =
            [run("t", "Command failed (exit code 1).\n"), run("u", "Command x"), run("t", "Command ok\n")].concat();
        let (found, bytes) = find(&m);
        assert_eq!(found, [1]);
        assert!(bytes > 400);
        clear(&mut m, &found);
        assert_eq!(m[1].content, NOTE);
        assert!(find(&m).0.is_empty());
        // A declined run tells nothing new, so the earlier result stays.
        let declined = [run("t", "Command ok\n"), run("t", "The user declined this")].concat();
        assert!(find(&declined).0.is_empty());
    }
}
