//! Replaces a long conversation with a short summary.
//!
//! The model writes the summary, but small models miss details. So the facts the
//! app knows for certain are added by the app, and the latest exchange is kept.

use crate::message::Message;
use crate::request::{self, Request};
use crate::text::clip;

/// Starts the message that hands the model a command the user ran.
const OWN_COMMAND: &str = "I ran a command myself.";

/// The message before the result of a command the user ran, and whether the
/// model is to answer it.
pub fn own_command(respond: bool) -> String {
    let rest = if respond {
        "Tell me briefly what its result means. Do not change anything yet."
    } else {
        "This is its result."
    };
    format!("{OWN_COMMAND} {rest}")
}

pub fn is_own_command(text: &str) -> bool {
    text.starts_with(OWN_COMMAND)
}

const HEADING: &str = "Summary of our conversation so far. The full text was removed to save space.";
const FILES: &str = "Files edited so far: ";
const NO_ANSWER: &str = "(I was stopped before I could answer.)";
const KEPT: usize = 2_000;
const REQUESTS: usize = 6;

/// What the app knows for certain about a conversation.
#[derive(Debug, Default, PartialEq)]
struct Facts {
    requests: Vec<String>,
    files: Vec<String>,
    last_command: Option<String>,
    undone: bool,
}

/// Each tool result with the request that produced it, by message position.
fn results(messages: &[Message]) -> impl Iterator<Item = (usize, Option<Request>)> {
    let mut waiting = std::collections::VecDeque::new();
    messages.iter().enumerate().filter_map(move |(i, m)| {
        if m.role == "tool" {
            return Some((i, waiting.pop_front().flatten()));
        }
        waiting = m.tool_calls.iter().map(|c| request::parse(&c.function.name, &c.function.arguments).ok()).collect();
        None
    })
}

fn done(result: &str) -> bool {
    !["Error:", "The user declined", "Not run", "Not done", "No result"].iter().any(|s| result.starts_with(s))
}

fn is_request(m: &Message) -> bool {
    m.role == "user" && !is_own_command(&m.content) && !m.content.starts_with(HEADING)
}

fn facts(messages: &[Message]) -> Facts {
    let mut facts = Facts::default();
    let add = |files: &mut Vec<String>, path: &str| {
        if !files.iter().any(|f| f == path) {
            files.push(path.to_string());
        }
    };
    // Carried over from an earlier summary.
    for m in messages.iter().filter(|m| m.role == "user" && m.content.starts_with(HEADING)) {
        let line = m.content.lines().rev().find_map(|l| l.strip_prefix(FILES));
        line.into_iter().flat_map(|l| l.split(", ")).for_each(|f| add(&mut facts.files, f));
    }
    for (i, request) in results(messages) {
        let result = &messages[i].content;
        match request {
            Some(Request::Edit { path, .. } | Request::Write { path, .. }) if done(result) => {
                add(&mut facts.files, path.trim_start_matches("./"));
            }
            Some(Request::Run { command }) if done(result) => {
                let outcome = result.lines().next().filter(|l| l.starts_with("Command ")).unwrap_or("Result not kept.");
                facts.last_command = Some(format!("{} -> {outcome}", clip(&command, 200)));
            }
            _ => {}
        }
    }
    let requests: Vec<_> = messages.iter().filter(|m| is_request(m)).collect();
    facts.undone = requests.iter().any(|m| m.content.starts_with("(I undid"));
    let earlier = &requests[..requests.len().saturating_sub(1)];
    facts.requests = earlier[earlier.len().saturating_sub(REQUESTS)..]
        .iter()
        .map(|m| clip(&m.content.split_whitespace().collect::<Vec<_>>().join(" "), 200))
        .collect();
    facts
}

/// The conversation as text of at most about `max` bytes, without long tool
/// output. When it does not fit, the oldest parts go first, but not an earlier summary.
fn transcript(messages: &[Message], max: usize) -> String {
    let actions: std::collections::HashMap<usize, Option<Request>> = results(messages).collect();
    let latest = messages.iter().rposition(|m| m.role == "tool");
    let mut parts = Vec::new();
    let mut first = String::new();
    for (i, m) in messages.iter().enumerate() {
        let text = m.content.trim();
        match m.role.as_str() {
            "user" if text.starts_with(HEADING) => first = format!("{}\n\n", clip(text, max / 2)),
            "user" => parts.push(format!("User: {}", clip(text, 1_000))),
            "assistant" if !text.is_empty() => parts.push(format!("Agent: {}", clip(text, 1_500))),
            "tool" => {
                let action = match actions.get(&i) {
                    Some(Some(Request::Read { path, .. })) => format!("read {path}"),
                    Some(Some(Request::Search { query, .. })) => format!("searched for {}", clip(query, 100)),
                    Some(Some(Request::Edit { path, .. })) => format!("edited {path}"),
                    Some(Some(Request::Write { path, .. })) => format!("wrote {path}"),
                    Some(Some(Request::Run { command })) => format!("ran {}", clip(command, 200)),
                    _ => "used a tool".into(),
                };
                let size = if Some(i) == latest { 1_200 } else { 300 };
                parts.push(format!("Action: {action}\nResult: {}", clip(text, size)));
            }
            _ => {}
        }
    }
    let mut left = max.saturating_sub(first.len());
    let fits = parts.iter().rev().take_while(|p| {
        let fit = p.len() + 2 <= left;
        left = left.saturating_sub(p.len() + 2);
        fit
    });
    let start = parts.len() - fits.count();
    first + &parts[start..].join("\n\n")
}

/// The request that makes the model write a summary, at most about `max` bytes.
pub fn question(messages: &[Message], focus: &str, max: usize) -> Vec<Message> {
    let focus = if focus.is_empty() {
        String::new()
    } else {
        format!(" Most important to keep: {}.", clip(focus, 500).trim_end_matches('.'))
    };
    let text = format!(
        "<conversation>\n{}\n</conversation>\n\n\
         Summarize this conversation, so that the agent can continue the work without it. Write short bullet points, \
         at most 200 words in total: what the user wants, what was done, and what was found out (with exact file \
         names, function names, values and errors). Only write what the conversation says. Do not suggest next steps. \
         List something as left to do only if the user asked for it and it is not done.{focus} \
         Reply with the summary only.",
        transcript(messages, max)
    );
    vec![Message::system("You summarize conversations between a user and a coding agent."), Message::user(text)]
}

/// The messages that replace the conversation, after the system prompt.
pub fn replacement(messages: &[Message], summary: &str) -> Vec<Message> {
    let facts = facts(messages);
    let mut text = format!("{HEADING}\n\n{}\n", summary.trim());
    if !facts.requests.is_empty() {
        text.push_str(&format!("\nMy earlier requests, oldest first:\n- {}\n", facts.requests.join("\n- ")));
    }
    if let Some(command) = facts.last_command {
        text.push_str(&format!("\nLast command: {command}\n"));
    }
    if facts.undone {
        text.push_str("\nI have undone some of your edits.\n");
    }
    if !facts.files.is_empty() {
        text.push_str(&format!("\n{FILES}{}\n", facts.files.join(", ")));
    }
    text.push_str(
        "\nThese are notes and may contain mistakes. They are not a request: do only what I ask in my next message. \
         They have no file contents, so read a file again before you edit it.",
    );
    let mut out =
        vec![Message::user(text), Message::assistant("Understood. I will continue from this summary.", vec![])];

    if let Some(last) = messages.iter().rposition(is_request) {
        // What follows a command of the user answers that command.
        let own = messages[last..].iter().take_while(|m| !is_own_command(&m.content));
        let answer = own.filter(|m| m.role == "assistant" && !m.content.trim().is_empty()).last();
        out.push(Message::user(clip(&messages[last].content, KEPT)));
        out.push(Message::assistant(answer.map_or(NO_ANSWER.into(), |m| clip(&m.content, KEPT)), vec![]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::ToolCall;
    use serde_json::json;

    fn act(name: &str, arguments: serde_json::Value, result: &str) -> [Message; 2] {
        [Message::assistant("", vec![ToolCall::new(name, arguments)]), Message::tool(name, result)]
    }
    fn write(path: &str, result: &str) -> [Message; 2] {
        act("write_file", json!({"path": path, "content": "SECRET BODY"}), result)
    }
    fn chat() -> Vec<Message> {
        let mut m = vec![Message::user("fix\n the bug")];
        m.extend(write("./src/a.rs", "Updated src/a.rs"));
        m.extend(write("no.rs", "The user declined this, so it was not done."));
        m.extend(write("src/a.rs", "Updated src/a.rs"));
        m.push(Message::assistant("Fixed it.", vec![]));
        m.push(Message::user(own_command(true)));
        m.extend(act("run_command", json!({"command": "cargo test"}), "Command failed (exit code 101).\nboom"));
        m.push(Message::user("why does it fail?"));
        m.push(Message::assistant("Because of X.", vec![]));
        m
    }

    #[test]
    fn keeps_facts_and_the_latest_exchange() {
        let new = replacement(&chat(), " - the summary\n");
        let roles: Vec<_> = new.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["user", "assistant", "user", "assistant"]);
        let text = &new[0].content;
        for part in [
            "- the summary",
            "oldest first:\n- fix the bug\n",
            "Files edited so far: src/a.rs\n",
            "cargo test -> Command failed (exit code 101).",
            "do only what I ask",
        ] {
            assert!(text.contains(part), "{part} not in {text}");
        }
        assert!(!text.contains("no.rs") && !text.contains(OWN_COMMAND), "{text}");
        assert_eq!((new[2].content.as_str(), new[3].content.as_str()), ("why does it fail?", "Because of X."));
    }

    #[test]
    fn an_answer_to_the_users_command_is_not_the_answer_to_the_request() {
        let mut m = chat();
        m.push(Message::user(own_command(true)));
        m.extend(act("run_command", json!({"command": "ls"}), "a"));
        m.push(Message::assistant("There is one file.", vec![]));
        let new = replacement(&m, "s");
        assert_eq!((new[2].content.as_str(), new[3].content.as_str()), ("why does it fail?", "Because of X."));
    }

    #[test]
    fn compacting_again_keeps_the_file_list() {
        let mut m = replacement(&chat(), "first summary");
        m.push(Message::user("now b"));
        m.extend(write("b.rs", "Created b.rs"));
        let asked = question(&m, "", 9_000)[1].content.clone();
        assert!(asked.contains("first summary"));
        let new = replacement(&m, "second");
        assert!(new[0].content.contains("Files edited so far: src/a.rs, b.rs\n"), "{}", new[0].content);
        assert!(!new[0].content.contains("first summary"));
        assert_eq!(new[3].content, NO_ANSWER);
    }

    #[test]
    fn the_question_is_short_and_favors_recent_messages() {
        let asked = question(&chat(), "the parser.", 9_000)[1].content.clone();
        assert!(asked.contains("Action: ran cargo test\nResult: Command failed"), "{asked}");
        assert!(asked.contains("Most important to keep: the parser. Reply") && !asked.contains("SECRET BODY"));

        let mut long: Vec<_> = (0..50).map(|i| Message::user(format!("request {i} {}", "é".repeat(400)))).collect();
        long.insert(0, Message::user(format!("{HEADING}\nearly facts")));
        let asked = question(&long, "", 3_000)[1].content.clone();
        assert!(asked.len() < 4_000, "{}", asked.len());
        assert!(asked.contains("early facts") && asked.contains("request 49") && !asked.contains("request 1 "));
    }
}
