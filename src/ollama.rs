//! The parts of Ollama's API this app needs.

use std::fmt;
use std::io::{self, ErrorKind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::Settings;
use crate::http::{self, Address, Response};
use crate::message::{Message, ToolCall};

const QUICK: Option<Duration> = Some(Duration::from_secs(15));

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    NotRunning(String),
    Interrupted,
    /// Ollama answered with an error.
    Api(String),
    /// The connection broke or the answer made no sense.
    Lost(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::NotRunning(at) => {
                write!(f, "Cannot reach Ollama at {at}. Start it with `ollama serve` or open the Ollama app.")
            }
            Self::Interrupted => write!(f, "Stopped."),
            Self::Api(e) => write!(f, "Ollama reported an error: {e}"),
            Self::Lost(e) => write!(f, "Lost the connection to Ollama: {e}"),
        }
    }
}

impl std::error::Error for Error {}

pub struct Client {
    address: Address,
    interrupt: &'static AtomicBool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelInfo {
    pub tools: bool,
    /// Runs on Ollama's servers instead of this machine.
    pub cloud: bool,
    /// The thinking settings it accepts. Empty if it does not say.
    pub thinking: Vec<Value>,
    /// The one it uses if none is set.
    pub thinking_default: Option<Value>,
    /// The options its author chose, such as the temperature.
    pub parameters: Vec<(String, String)>,
}

impl ModelInfo {
    pub fn temperature(&self) -> Option<f64> {
        self.parameters.iter().find(|(name, _)| name == "temperature").and_then(|(_, value)| value.parse().ok())
    }
}

pub enum Piece<'a> {
    Thinking,
    Text(&'a str),
}

#[derive(Debug, Default)]
pub struct Reply {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub prompt_tokens: usize,
    pub reply_tokens: usize,
    /// The reply hit its length limit.
    pub cut_off: bool,
}

pub struct ChatRequest<'a> {
    pub model: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a Value,
    pub settings: &'a Settings,
    pub max_reply: usize,
}

impl Client {
    pub fn new(address: Address, interrupt: &'static AtomicBool) -> Self {
        Self { address, interrupt }
    }

    /// Names of the installed models that run on this machine.
    pub fn models(&self) -> Result<Vec<String>, Error> {
        let reply = self.json("GET", "/api/tags", "")?;
        let models = reply["models"].as_array().cloned().unwrap_or_default();
        Ok(models
            .iter()
            .filter(|m| !is_remote(m))
            .filter_map(|m| m["name"].as_str())
            .filter(|n| !cloud_name(n))
            .map(String::from)
            .collect())
    }

    pub fn show(&self, model: &str) -> Result<ModelInfo, Error> {
        let reply = self.json("POST", "/api/show", &json!({"model": model}).to_string())?;
        let tools = reply["capabilities"].as_array().is_some_and(|c| c.iter().any(|v| v == "tools"));
        let thinking = reply["thinking"]["values"].as_array().cloned().unwrap_or_default();
        // One setting per line: a name, spaces, and a value.
        let parameters = reply["parameters"].as_str().unwrap_or("").lines();
        let parameters = parameters
            .filter_map(|l| l.trim().split_once(char::is_whitespace))
            .map(|(name, value)| (name.to_string(), value.trim().to_string()))
            .collect();
        Ok(ModelInfo {
            tools,
            thinking,
            thinking_default: reply["thinking"].get("default").cloned(),
            parameters,
            cloud: cloud_name(model) || is_remote(&reply),
        })
    }

    /// The context size Ollama really gave a loaded model.
    pub fn context_length(&self, model: &str) -> Result<Option<usize>, Error> {
        let reply = self.json("GET", "/api/ps", "")?;
        let full = if model.contains(':') { model.to_string() } else { format!("{model}:latest") };
        let models = reply["models"].as_array().cloned().unwrap_or_default();
        let loaded = models.iter().find(|m| m["name"] == *full || m["model"] == *full);
        Ok(loaded.and_then(|m| m["context_length"].as_u64()).filter(|n| *n > 0).map(|n| n as usize))
    }

    /// Runs one model reply, passing pieces to `on_piece` as they arrive.
    pub fn chat(&self, request: &ChatRequest, on_piece: &mut dyn FnMut(Piece)) -> Result<Reply, (Error, String)> {
        let mut options = request.settings.options.clone();
        options.insert("num_ctx".into(), json!(request.settings.context));
        options.insert("num_predict".into(), json!(request.max_reply));
        let mut body = json!({
            "model": request.model,
            "messages": request.messages,
            "tools": request.tools,
            "stream": true,
            "options": options,
        });
        // Left out unless set, so that the model's own defaults apply.
        if let Some(think) = &request.settings.think {
            body["think"] = json!(think);
        }
        if let Some(time) = &request.settings.keep_alive {
            body["keep_alive"] = json!(time);
        }
        let mut reply = Reply::default();
        match self.stream(&body.to_string(), &mut reply, on_piece) {
            Ok(()) => Ok(reply),
            Err(e) => Err((e, reply.content)),
        }
    }

    fn stream(&self, body: &str, reply: &mut Reply, on_piece: &mut dyn FnMut(Piece)) -> Result<(), Error> {
        let mut response = self.send("POST", "/api/chat", body, None)?;
        while let Some(line) = response.line().map_err(|e| self.lost(e))? {
            if line.trim().is_empty() {
                continue;
            }
            let part: Value =
                serde_json::from_str(&line).map_err(|_| Error::Lost("the reply was not valid JSON".into()))?;
            if let Some(e) = part["error"].as_str() {
                return Err(Error::Api(e.into()));
            }
            let message = &part["message"];
            if message["thinking"].as_str().is_some_and(|t| !t.is_empty()) {
                on_piece(Piece::Thinking);
            }
            if let Some(text) = message["content"].as_str().filter(|t| !t.is_empty()) {
                reply.content.push_str(text);
                on_piece(Piece::Text(text));
            }
            for call in message["tool_calls"].as_array().into_iter().flatten() {
                reply.tool_calls.extend(serde_json::from_value::<ToolCall>(call.clone()));
            }
            if part["done"] == true {
                reply.prompt_tokens = part["prompt_eval_count"].as_u64().unwrap_or(0) as usize;
                reply.reply_tokens = part["eval_count"].as_u64().unwrap_or(0) as usize;
                reply.cut_off = part["done_reason"] == "length";
                return Ok(());
            }
        }
        Err(Error::Lost("the reply ended early".into()))
    }

    fn json(&self, method: &str, path: &str, body: &str) -> Result<Value, Error> {
        let text = self.send(method, path, body, QUICK)?.text().map_err(|e| self.lost(e))?;
        serde_json::from_str(&text).map_err(|_| Error::Lost("the reply was not valid JSON".into()))
    }

    fn send(&self, method: &str, path: &str, body: &str, idle: Option<Duration>) -> Result<Response, Error> {
        let mut response = http::send(&self.address, method, path, body, idle, self.interrupt).map_err(|e| match e
            .kind()
        {
            ErrorKind::ConnectionRefused | ErrorKind::NotFound => Error::NotRunning(self.address.to_string()),
            _ if self.interrupt.load(Ordering::Relaxed) => Error::Interrupted,
            ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable => Error::NotRunning(self.address.to_string()),
            _ => self.lost(e),
        })?;
        if response.status == 200 {
            return Ok(response);
        }
        let text = response.text().unwrap_or_default();
        let detail = serde_json::from_str::<Value>(&text).ok().and_then(|v| v["error"].as_str().map(String::from));
        Err(Error::Api(detail.unwrap_or_else(|| format!("status {}", response.status))))
    }

    fn lost(&self, e: io::Error) -> Error {
        if self.interrupt.load(Ordering::Relaxed) { Error::Interrupted } else { Error::Lost(e.to_string()) }
    }
}

fn is_remote(v: &Value) -> bool {
    ["remote_host", "remote_model"].iter().any(|k| v[k].as_str().is_some_and(|s| !s.is_empty()))
}

fn cloud_name(name: &str) -> bool {
    name.rsplit_once(':').is_some_and(|(_, tag)| tag == "cloud" || tag.ends_with("-cloud"))
}
