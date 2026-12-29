//! A scripted stand-in for Ollama.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

pub enum Script {
    /// Lines of a streamed reply, sent in awkwardly split chunks.
    Stream(Vec<Value>),
    Status(u16, Value),
    /// Some text, then the connection drops.
    Drop(&'static str),
    /// Nothing at all until the client gives up.
    Hang,
}

pub struct Fake {
    pub url: String,
    pub chats: Arc<Mutex<Vec<Value>>>,
    pub hung_up: Arc<Mutex<bool>>,
}

pub fn text(s: &str) -> Script {
    Script::Stream(vec![json!({"message": {"role": "assistant", "content": s}, "done": false}), done()])
}

pub fn call(name: &str, arguments: Value) -> Script {
    calls(&[(name, arguments)])
}

pub fn calls(list: &[(&str, Value)]) -> Script {
    let list: Vec<_> = list.iter().map(|(n, a)| json!({"function": {"name": n, "arguments": a}})).collect();
    Script::Stream(vec![
        json!({"message": {"role": "assistant", "content": "", "thinking": "hmm"}, "done": false}),
        json!({"message": {"role": "assistant", "content": "", "tool_calls": list}, "done": false}),
        done(),
    ])
}

pub fn done() -> Value {
    json!({"message": {"role": "assistant", "content": ""}, "done": true, "done_reason": "stop",
        "prompt_eval_count": 500, "eval_count": 20})
}

/// Starts a server that answers `/api/chat` from `script`, in order.
pub fn serve(script: Vec<Script>) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let chats = Arc::new(Mutex::new(Vec::new()));
    let hung_up = Arc::new(Mutex::new(false));
    let (seen, hung) = (chats.clone(), hung_up.clone());
    std::thread::spawn(move || {
        let mut script = script.into_iter();
        for stream in listener.incoming() {
            let _ = answer(stream.unwrap(), &mut script, &seen, &hung);
        }
    });
    Fake { url, chats, hung_up }
}

fn answer(
    mut stream: TcpStream,
    script: &mut dyn Iterator<Item = Script>,
    chats: &Mutex<Vec<Value>>,
    hung: &Mutex<bool>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        if line.trim().is_empty() {
            break;
        }
        if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
            length = v.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let path = first.split(' ').nth(1).unwrap_or("").to_string();
    match path.as_str() {
        "/api/tags" => {
            let models = json!({"models": [{"name": "tiny:1b"}, {"name": "notools:1b"},
                {"name": "far:latest", "remote_host": "https://ollama.com"}]});
            return whole(&mut stream, 200, &models);
        }
        "/api/show" => {
            return match body["model"].as_str().unwrap_or("") {
                "tiny:1b" => whole(&mut stream, 200, &json!({"capabilities": ["completion", "tools"]})),
                "cool:1b" => {
                    let parameters = "top_k                          50\ntemperature                    0.1";
                    whole(&mut stream, 200, &json!({"capabilities": ["tools"], "parameters": parameters}))
                }
                "notools:1b" => whole(&mut stream, 200, &json!({"capabilities": ["completion"]})),
                "far" => whole(&mut stream, 200, &json!({"capabilities": ["tools"], "remote_host": "https://x"})),
                m => whole(&mut stream, 404, &json!({"error": format!("model '{m}' not found")})),
            };
        }
        "/api/ps" => {
            return whole(&mut stream, 200, &json!({"models": [{"name": "tiny:1b", "context_length": 4096}]}));
        }
        _ => {}
    }
    chats.lock().unwrap().push(body);
    match script.next() {
        Some(Script::Stream(parts)) => {
            write!(stream, "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")?;
            let bytes: Vec<u8> = parts.iter().flat_map(|p| format!("{p}\n").into_bytes()).collect();
            for piece in bytes.chunks(7) {
                write!(stream, "{:x}\r\n", piece.len())?;
                stream.write_all(piece)?;
                write!(stream, "\r\n")?;
            }
            write!(stream, "0\r\n\r\n")
        }
        Some(Script::Status(code, body)) => whole(&mut stream, code, &body),
        Some(Script::Drop(s)) => {
            let part = format!("{}\n", json!({"message": {"content": s}, "done": false}));
            write!(stream, "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{part}\r\n", part.len())
        }
        Some(Script::Hang) => {
            let _ = reader.read(&mut [0; 1]);
            *hung.lock().unwrap() = true;
            Ok(())
        }
        None => whole(&mut stream, 500, &json!({"error": "script ended"})),
    }
}

fn whole(stream: &mut TcpStream, code: u16, body: &Value) -> std::io::Result<()> {
    let body = body.to_string();
    write!(stream, "HTTP/1.1 {code} X\r\nContent-Length: {}\r\n\r\n{body}", body.len())
}
