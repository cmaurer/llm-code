//! Tool definitions, and turning a model's tool call into a checked request.

use serde_json::{Map, Value, json};

use crate::message::ToolCall;

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Read { path: String, start_line: usize, limit: Option<usize> },
    Search { query: String, path: String },
    Edit { path: String, old_text: String, new_text: String },
    Write { path: String, content: String },
    Run { command: String },
}

pub fn definitions() -> Value {
    let tool = |name: &str, description: &str, properties: Value, required: Value| {
        json!({"type": "function", "function": {"name": name, "description": description,
            "parameters": {"type": "object", "properties": properties, "required": required}}})
    };
    let text = |d: &str| json!({"type": "string", "description": d});
    json!([
        tool(
            "read_file",
            "Read a file, or list a folder (the project folder is .).",
            json!({"path": text("Path relative to the project"),
                "start_line": {"type": "integer", "description": "First line to read (default 1)"},
                "limit": {"type": "integer", "description": "How many lines to read (default: all)"}}),
            json!(["path"])
        ),
        tool(
            "search",
            "Find text inside files, and files by name. Accepts a regular expression, or a name pattern like *.rs.",
            json!({"query": text("What to find"), "path": text("Folder or file to search (default: whole project)")}),
            json!(["query"])
        ),
        tool(
            "edit_file",
            "Replace a few lines in a file. Read the file first. To add code, replace one line with itself plus the new code.",
            json!({"path": text("Path relative to the project"),
                "old_text": text("The 1 to 3 lines to replace, copied exactly. Must occur only once"),
                "new_text": text("Text to put in its place")}),
            json!(["path", "old_text", "new_text"])
        ),
        tool(
            "write_file",
            "Create a new file, or replace a whole file. To change part of a file use edit_file.",
            json!({"path": text("Path relative to the project"), "content": text("The complete file contents")}),
            json!(["path", "content"])
        ),
        tool(
            "run_command",
            "Run a shell command in the project folder, for example to build or test.",
            json!({"command": text("The command")}),
            json!(["command"])
        ),
    ])
}

/// The tool a name refers to, allowing for common variations.
fn canonical(name: &str) -> Option<&'static str> {
    let name = name.rsplit(['.', ':']).next().unwrap_or(name).to_lowercase();
    Some(match name.as_str() {
        "read_file" | "read" | "open_file" => "read_file",
        "list_dir" | "list_directory" | "list_files" | "list" | "ls" => "read_file",
        "search" | "grep" | "search_files" | "find_files" | "glob" => "search",
        "edit_file" | "edit" | "str_replace" | "replace" => "edit_file",
        "write_file" | "write" | "create_file" => "write_file",
        "run_command" | "run" | "bash" | "shell" | "execute_command" => "run_command",
        _ => return None,
    })
}

/// Checks a tool call. The error is written for the model.
pub fn parse(name: &str, arguments: &Value) -> Result<Request, String> {
    let Some(tool) = canonical(name) else {
        return Err(format!(
            "There is no tool called {name}. Use read_file, search, edit_file, write_file or run_command."
        ));
    };
    let decoded = match arguments {
        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        other => other.clone(),
    };
    let empty = Map::new();
    let args = Args { tool, map: decoded.as_object().unwrap_or(&empty) };
    let path = || {
        let path = args.text("path", &["file_path", "file", "filename", "filepath"])?;
        Ok::<_, String>(path.trim_matches(['"', '\'', '`', ' ']).to_string())
    };
    Ok(match tool {
        // A listing call without a path means the project folder.
        "read_file" if name.to_lowercase().starts_with('l') => {
            Request::Read { path: path().unwrap_or_else(|_| ".".into()), start_line: 1, limit: None }
        }
        "read_file" => Request::Read {
            path: path()?,
            start_line: args.number(&["start_line", "offset", "line"]).unwrap_or(1),
            limit: args.limit(),
        },
        "search" => Request::Search {
            query: args.text("query", &["pattern", "text", "regex"])?,
            path: path().ok().filter(|p| !p.is_empty()).unwrap_or_else(|| ".".into()),
        },
        "edit_file" => Request::Edit {
            path: path()?,
            old_text: args.text("old_text", &["old_string", "old_str", "old"])?,
            new_text: args.text("new_text", &["new_string", "new_str", "new"])?,
        },
        "write_file" => Request::Write { path: path()?, content: args.text("content", &["contents", "text"])? },
        _ => {
            let command = args.text("command", &["cmd", "script"])?;
            if command.trim().is_empty() {
                return Err(args.usage());
            }
            Request::Run { command }
        }
    })
}

struct Args<'a> {
    tool: &'static str,
    map: &'a Map<String, Value>,
}

impl Args<'_> {
    fn text(&self, name: &str, aliases: &[&str]) -> Result<String, String> {
        let found = std::iter::once(&name).chain(aliases).find_map(|k| self.map.get(*k));
        match found {
            Some(Value::String(s)) => Ok(s.clone()),
            Some(v @ (Value::Number(_) | Value::Bool(_))) => Ok(v.to_string()),
            _ => Err(self.usage()),
        }
    }

    /// A line number or count. Models sometimes send these as text.
    fn number(&self, names: &[&str]) -> Option<usize> {
        let n = match names.iter().find_map(|k| self.map.get(*k))? {
            Value::String(s) => s.trim().parse().ok()?,
            v => v.as_f64()?,
        };
        Some((n as usize).max(1))
    }

    fn limit(&self) -> Option<usize> {
        self.number(&["limit", "max_lines", "num_lines"]).or_else(|| {
            let start = self.number(&["start_line", "offset", "line"]).unwrap_or(1);
            self.number(&["end_line"])?.checked_sub(start).map(|n| n + 1)
        })
    }

    fn usage(&self) -> String {
        let expected = match self.tool {
            "read_file" => "path (text) and optionally start_line and limit (numbers)",
            "search" => "query (text) and optionally path (text)",
            "edit_file" => "path (text), old_text (text) and new_text (text)",
            "write_file" => "path (text) and content (text)",
            _ => "command (text)",
        };
        format!("Nothing was done: missing or wrong arguments. {} needs {expected}.", self.tool)
    }
}

/// Finds tool calls a model wrote as text instead of using the tool interface.
/// Only a whole message, `<tool_call>` tags or a final code block count, so an
/// example in the middle of an explanation is not run.
pub fn from_text(content: &str) -> Vec<ToolCall> {
    let text = content.trim();
    let mut found = Vec::new();
    let mut rest = text;
    while let Some((_, after)) = rest.split_once("<tool_call>") {
        let (body, next) = after.split_once("</tool_call>").unwrap_or((after, ""));
        found.extend(call(body));
        rest = next;
    }
    if !found.is_empty() {
        return found;
    }
    if let Some(one) = call(text) {
        return vec![one];
    }
    let block = text.strip_suffix("```").and_then(|t| t.rsplit_once("```"));
    block.and_then(|(_, b)| call(b.trim_start_matches(|c: char| c.is_alphabetic()))).into_iter().collect()
}

fn call(text: &str) -> Option<ToolCall> {
    let value: Value = serde_json::from_str(text.trim()).ok()?;
    let value = value.get("function").filter(|f| f.is_object()).unwrap_or(&value);
    let name = value.get("name")?.as_str()?;
    canonical(name)?;
    let arguments = value.get("arguments").or_else(|| value.get("parameters"))?;
    Some(ToolCall::new(name, arguments.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definitions_parse_and_stay_small() {
        let defs = definitions();
        for d in defs.as_array().unwrap() {
            let f = &d["function"];
            let mut args = Map::new();
            for r in f["parameters"]["required"].as_array().unwrap() {
                args.insert(r.as_str().unwrap().into(), "x".into());
            }
            assert!(parse(f["name"].as_str().unwrap(), &args.into()).is_ok());
        }
        assert!(defs.to_string().len() < 2_800, "{}", defs.to_string().len());
    }

    #[test]
    fn repairs_common_mistakes() {
        let read = Request::Read { path: "a.rs".into(), start_line: 12, limit: None };
        assert_eq!(parse("read_file", &json!(r#"{"path":"a.rs","start_line":"12"}"#)).unwrap(), read);
        assert_eq!(parse("Read", &json!({"file_path": "a.rs", "start_line": 12.0})).unwrap(), read);
        assert_eq!(
            parse("list_dir", &json!({})).unwrap(),
            Request::Read { path: ".".into(), start_line: 1, limit: None }
        );
        assert_eq!(parse("bash", &json!({"cmd": "ls"})).unwrap(), Request::Run { command: "ls".into() });
        let part = Request::Read { path: "a.rs".into(), start_line: 12, limit: Some(15) };
        assert_eq!(parse("read_file", &json!({"path": "a.rs", "offset": "12", "limit": "15"})).unwrap(), part);
        assert_eq!(parse("read_file", &json!({"path": "a.rs", "start_line": 12, "end_line": 26})).unwrap(), part);
        assert_eq!(
            parse("read_file", &json!({"path": "a", "start_line": -4})).unwrap(),
            Request::Read { path: "a".into(), start_line: 1, limit: None }
        );
    }

    #[test]
    fn stray_quotes_around_paths_are_removed() {
        let want = Request::Read { path: "a b.rs".into(), start_line: 1, limit: None };
        assert_eq!(parse("read_file", &json!({"path": "`a b.rs\""})).unwrap(), want);
    }

    #[test]
    fn explains_what_is_missing() {
        assert!(parse("edit_file", &json!({"path": "a"})).unwrap_err().contains("old_text"));
        assert!(parse("run_command", &json!({"command": " "})).is_err());
        assert!(parse("read_file", &json!("not json")).unwrap_err().contains("path"));
        assert!(parse("fly", &json!({})).unwrap_err().contains("no tool called fly"));
    }

    #[test]
    fn finds_calls_written_as_text() {
        let json = r#"{"name":"read_file","arguments":{"path":"a"}}"#;
        let want = vec![ToolCall::new("read_file", json!({"path": "a"}))];
        assert_eq!(from_text(json), want);
        assert_eq!(from_text(&format!("Reading.\n<tool_call>\n{json}\n</tool_call>")), want);
        assert_eq!(from_text(&format!("Reading.\n```json\n{json}\n```")), want);
        assert!(from_text(&format!("```json\n{json}\n```\nis an example of a call.")).is_empty());
        assert!(from_text(r#"{"name":"demo","arguments":{}}"#).is_empty());
        assert!(from_text("plain answer").is_empty());
    }
}
