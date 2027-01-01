//! The loop: ask the model, run the tools it calls, repeat until it answers.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::compact;
use crate::config::{Settings, Think};
use crate::context::{Meter, cleared_now, trim};
use crate::init;
use crate::instructions;
use crate::mentions;
use crate::message::{Message, ToolCall};
use crate::ollama::{ChatRequest, Client, Error, Piece, Reply};
use crate::request::{self, Request};
use crate::session::{self, Saved, Session};
use crate::superseded;
use crate::text::{clip, visible};
use crate::tools::{Pending, Prepared, Toolbox, overview};

pub const STEP_LIMIT: usize = 25;
const REPEAT_LIMIT: usize = 3;
const MAX_INSTRUCTIONS: usize = 3_500;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Approval {
    Yes,
    No,
    Always,
    /// Decline and end the turn.
    Stop,
}

/// Everything the agent shows to or asks of the user.
pub trait Ui {
    fn waiting(&mut self);
    fn thinking(&mut self);
    fn text(&mut self, text: &str);
    fn end_text(&mut self);
    fn tool(&mut self, summary: &str);
    fn notice(&mut self, text: &str);
    /// Shows a change. Called for every change, also when already approved.
    fn preview(&mut self, change: &Pending);
    fn approve(&mut self, change: &Pending) -> Approval;
    fn ask_continue(&mut self, question: &str) -> bool;
}

#[derive(Debug, PartialEq)]
pub enum End {
    Finished,
    Stopped,
}

pub struct Agent {
    client: Client,
    model: String,
    settings: Settings,
    /// The context Ollama really gives, which can be less than asked for.
    limit: usize,
    limit_known: bool,
    /// Whether this turn already mentioned that content was dropped.
    trim_noted: bool,
    toolbox: Toolbox,
    tools: Value,
    messages: Vec<Message>,
    meter: Meter,
    /// The instruction files in use.
    pub instructions: Vec<String>,
    project: PathBuf,
    sessions: PathBuf,
    session: Option<Session>,
    allow_edits: bool,
    allow_commands: HashSet<String>,
    interrupt: &'static AtomicBool,
    step_limit: usize,
    pub stats: Stats,
    /// Files whose edits were undone since the last message.
    undone: Vec<String>,
}

pub struct Options {
    pub model: String,
    pub settings: Settings,
    pub command_timeout: Duration,
    /// Canonical project folder.
    pub project: PathBuf,
    /// The user's home folder, for their own instructions.
    pub home: PathBuf,
    /// Folder for saved conversations.
    pub sessions: PathBuf,
    /// Added to the system prompt.
    pub extra_prompt: String,
    /// Replies of the model in one turn before asking whether to go on.
    pub step_limit: usize,
}

/// What the work has taken so far.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Stats {
    pub replies: usize,
    pub input_tokens: usize,
    pub output_tokens: usize,
}

impl Agent {
    pub fn new(client: Client, options: Options, interrupt: &'static AtomicBool, ui: &mut dyn Ui) -> Self {
        let tools = request::definitions();
        let found = instructions::load(&options.project, &options.home, MAX_INSTRUCTIONS);
        found.notices.iter().for_each(|n| ui.notice(&visible(n)));
        let mut agent = Self {
            client,
            model: String::new(),
            settings: Settings::default(),
            limit: 0,
            limit_known: false,
            trim_noted: false,
            toolbox: Toolbox::new(options.project.clone(), options.command_timeout, interrupt),
            meter: Meter::new(tools.to_string().len()),
            tools,
            messages: vec![Message::system(system_prompt(&options.project, &found.text, &options.extra_prompt))],
            instructions: found.names,
            project: options.project,
            sessions: options.sessions,
            session: None,
            allow_edits: false,
            allow_commands: HashSet::new(),
            interrupt,
            step_limit: options.step_limit,
            stats: Stats::default(),
            undone: Vec::new(),
        };
        agent.set_model(options.model, options.settings);
        agent
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn set_model(&mut self, model: String, settings: Settings) {
        self.model = model;
        self.limit = settings.context;
        self.settings = settings;
        self.limit_known = false;
        self.meter = Meter::new(self.tools.to_string().len());
        self.toolbox.fit_context(self.limit);
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// What runs without asking: all edits, and how many commands.
    pub fn approved(&self) -> (bool, usize) {
        (self.allow_edits, self.allow_commands.len())
    }

    pub fn set_think(&mut self, think: Option<Think>) {
        self.settings.think = think;
    }

    /// Estimated tokens in use, and the most that fit.
    pub fn usage(&self) -> (usize, usize) {
        (self.meter.estimate(&self.messages), self.limit)
    }

    /// Starts a new conversation. Standing approvals end with the old one.
    pub fn clear(&mut self) {
        self.messages.truncate(1);
        self.session = None;
        self.toolbox.forget();
        self.undone.clear();
        self.allow_edits = false;
        self.allow_commands.clear();
    }

    /// Continues the last conversation in this project. Returns its length.
    pub fn resume(&mut self) -> std::io::Result<usize> {
        match self.saved(1)?.first() {
            Some(saved) => self.resume_from(saved),
            None => Ok(0),
        }
    }

    /// Continues a saved conversation. Returns its length.
    pub fn resume_from(&mut self, saved: &Saved) -> std::io::Result<usize> {
        let (session, messages) = Session::open(saved)?;
        let count = messages.len();
        self.clear();
        self.messages.extend(messages);
        self.session = Some(session);
        Ok(count)
    }

    /// Earlier conversations in this project, last used first.
    pub fn saved(&self, limit: usize) -> std::io::Result<Vec<Saved>> {
        session::list(&self.sessions, &self.project, limit)
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session.as_ref().map(|s| s.id.as_str())
    }

    /// The model's answer to the last message, if it gave one.
    pub fn answer(&self) -> &str {
        self.messages.last().filter(|m| m.role == "assistant").map_or("", |m| m.content.trim())
    }

    /// Handles one message from the user.
    pub fn turn(&mut self, input: &str, ui: &mut dyn Ui) -> Result<End, Error> {
        self.turn_with(input, "", ui)
    }

    /// Like `turn`, with text that belongs to the message but was not typed by
    /// the user. File mentions in it are not followed.
    pub fn turn_with(&mut self, typed: &str, piped: &str, ui: &mut dyn Ui) -> Result<End, Error> {
        self.trim_noted = false;
        // Clearing makes Ollama read everything after it again, so it is done only
        // between requests, and only when it frees a good part of the context.
        self.clear_superseded(self.limit / 8);
        self.toolbox.next_request();
        let input = if piped.is_empty() {
            typed.to_string()
        } else {
            format!("{typed}\n\nThis is about the following text, which is complete:\n<input>\n{piped}\n</input>")
        };
        let input = if self.undone.is_empty() {
            input
        } else {
            let files = std::mem::take(&mut self.undone).join(", ");
            format!("(I undid your last edits to these files: {files}. Read them again before editing.)\n\n{input}")
        };
        self.push(Message::user(&input), ui);
        self.attach(typed, ui);
        self.work(false, ui)
    }

    /// Lets the model answer a command the user ran with `shell`.
    pub fn respond(&mut self, ui: &mut dyn Ui) -> Result<End, Error> {
        self.trim_noted = false;
        self.toolbox.next_request();
        self.work(true, ui)
    }

    /// Asks the model and runs its tools until it has answered. With `explain`,
    /// the first text is the answer, even if the model wants to go on.
    fn work(&mut self, explain: bool, ui: &mut dyn Ui) -> Result<End, Error> {
        let mut steps = 0;
        let mut last: Option<ToolCall> = None;
        let mut repeats = 0;
        loop {
            if steps == self.step_limit {
                if !ui.ask_continue(&format!("The model has taken {steps} steps. Keep going?")) {
                    return Ok(End::Stopped);
                }
                steps = 0;
            }
            steps += 1;
            let reply = match self.ask(ui)? {
                Some(reply) => reply,
                None => return Ok(End::Stopped),
            };
            let Reply { mut content, tool_calls: mut calls, cut_off, .. } = reply;
            if calls.is_empty() {
                calls = request::from_text(&content);
                if !calls.is_empty() {
                    content.clear();
                }
            }
            let empty = content.trim().is_empty();
            if explain && !empty {
                calls.clear();
            }
            if !(empty && calls.is_empty()) {
                self.push(Message::assistant(content, calls.clone()), ui);
            }
            if cut_off {
                ui.notice("The reply was cut off at its length limit.");
            }
            if calls.is_empty() {
                if empty && !cut_off {
                    ui.notice("The model gave an empty reply. Try rephrasing your request.");
                }
                return Ok(if empty { End::Stopped } else { End::Finished });
            }

            let mut stopped = false;
            let before = self.meter.estimate(&self.messages);
            for call in calls {
                let name = call.function.name.clone();
                // Leave room for the model to read these results before asking for more.
                if !stopped && self.meter.estimate(&self.messages) - before > self.limit / 5 {
                    let later = "Not done yet: too much at once. First write down what you learned from the results \
                                 above, then call this again.";
                    self.push(Message::tool(&name, later), ui);
                    continue;
                }
                if stopped {
                    self.push(Message::tool(&name, "Not run: the user stopped."), ui);
                    continue;
                }
                let same = last.as_ref().is_some_and(|l| l.function == call.function);
                repeats = if same { repeats + 1 } else { 1 };
                if repeats >= REPEAT_LIMIT {
                    let question = format!(
                        "The model called {name} {REPEAT_LIMIT} times in a row with the same input. Keep going?"
                    );
                    if ui.ask_continue(&question) {
                        repeats = 1;
                    } else {
                        stopped = true;
                        self.push(Message::tool(&name, "Not run: this call was repeated without progress."), ui);
                        continue;
                    }
                }
                last = Some(call.clone());
                let (result, stop) = self.run(&call, ui);
                self.push(Message::tool(&name, result), ui);
                stopped = stop || self.interrupt.load(Ordering::Relaxed);
            }
            if stopped {
                ui.notice("Stopped.");
                return Ok(End::Stopped);
            }
        }
    }

    /// Reads the files mentioned in a message, as if the model had asked for them.
    fn attach(&mut self, input: &str, ui: &mut dyn Ui) {
        let mut read = Vec::new();
        let mut skipped = Vec::new();
        let mut size = 0;
        for path in mentions::find(input) {
            let name = mentions::quote(&path);
            if size / 3 > self.limit / 4 {
                skipped.push(name);
                continue;
            }
            match self.toolbox.prepare(Request::Read { path: path.clone(), start_line: 1, limit: None }) {
                Ok(Prepared::Done { summary, result }) => {
                    ui.tool(&summary);
                    size += result.len();
                    read.push((ToolCall::new("read_file", json!({"path": path})), result));
                }
                Err(e) if mentions::looks_like_path(&path) => {
                    ui.notice(&format!(
                        "{name} was not included. {}",
                        e.replace(" Use search to find the right path.", "")
                    ));
                }
                _ => {}
            }
        }
        if !skipped.is_empty() {
            let skipped = skipped.join(", ");
            ui.notice(&format!("Not included, as it is too much at once: {skipped}. The model can still read them."));
        }
        if !read.is_empty() {
            let (calls, results): (Vec<_>, Vec<_>) = read.into_iter().unzip();
            self.push(Message::assistant("", calls), ui);
            for result in results {
                self.push(Message::tool("read_file", result), ui);
            }
        }
    }

    /// Reverses the file edits of the last request that made any.
    pub fn undo(&mut self) -> Result<Vec<String>, String> {
        let (files, done): (Vec<_>, Vec<_>) = self.toolbox.undo()?.into_iter().unzip();
        self.undone.extend(files);
        Ok(done)
    }

    /// Runs a command the user typed, and adds the result to the
    /// conversation. Returns the output to show. With `respond`, the model is
    /// asked to answer, which the function `respond` starts.
    pub fn shell(&mut self, command: &str, respond: bool, ui: &mut dyn Ui) -> Result<String, String> {
        let (shown, result) = self.toolbox.commit(Pending::Run { command: command.into() })?;
        self.push(Message::user(compact::own_command(respond)), ui);
        self.push(Message::assistant("", vec![ToolCall::new("run_command", json!({"command": command}))]), ui);
        self.push(Message::tool("run_command", result), ui);
        Ok(shown)
    }

    /// Asks a question outside of the conversation, without tools. None if there
    /// is no complete answer.
    fn ask_once(&mut self, question: &[Message], show: bool, ui: &mut dyn Ui) -> Result<Option<String>, Error> {
        ui.waiting();
        let request = ChatRequest {
            model: &self.model,
            messages: question,
            tools: &json!([]),
            settings: &self.settings,
            // The question takes up to half. Thinking counts as part of the reply.
            max_reply: self.limit / 2,
        };
        let result = self.client.chat(&request, &mut |piece| match piece {
            Piece::Text(t) if show => ui.text(t),
            Piece::Text(_) => ui.waiting(),
            Piece::Thinking => ui.thinking(),
        });
        ui.end_text();
        let reply = result.map_err(|(e, _)| e)?;
        Ok(Some(reply.content).filter(|c| !reply.cut_off && !c.trim().is_empty()))
    }

    /// Lets the model write instructions for this project, and the user approve
    /// them. Returns whether the file was written.
    pub fn init(&mut self, ui: &mut dyn Ui) -> Result<bool, Error> {
        let question = init::question(&self.project, self.limit);
        let Some(answer) = self.ask_once(&question, false, ui)? else {
            return Err(Error::Api("The model did not write usable instructions.".into()));
        };
        self.toolbox.next_request();
        let call = ToolCall::new("write_file", json!({"path": init::FILE, "content": init::unwrap(&answer)}));
        self.run(&call, ui);
        Ok(self.project.join(init::FILE).exists())
    }

    /// Replaces the conversation with a summary the model writes, keeping the
    /// latest exchange. Changes nothing unless that worked. Returns the
    /// estimated tokens before and after, or None if there was no gain.
    pub fn compact(&mut self, focus: &str, ui: &mut dyn Ui) -> Result<Option<(usize, usize)>, Error> {
        let before = self.meter.estimate(&self.messages);
        // Not worth the wait, and a summary could be longer than the original.
        if before - self.meter.estimate(&self.messages[..1]) < 500 {
            return Ok(None);
        }
        let question = compact::question(&self.messages[1..], focus, self.limit);
        let Some(summary) = self.ask_once(&question, true, ui)? else {
            return Err(Error::Api("The model did not write a usable summary.".into()));
        };
        let mut messages = vec![self.messages[0].clone()];
        messages.extend(compact::replacement(&self.messages[1..], &summary));
        let after = self.meter.estimate(&messages);
        if after >= before {
            return Ok(None);
        }
        if let Some(session) = &mut self.session
            && let Err(e) = session.compacted(&messages[1..])
        {
            ui.notice(&format!("Could not save the shorter conversation: {e}"));
        }
        self.messages = messages;
        // The model no longer has the files it read.
        self.toolbox.forget();
        Ok(Some((before, after)))
    }

    /// Clears results that newer ones replace, if that frees at least `tokens`.
    fn clear_superseded(&mut self, tokens: usize) {
        let (found, bytes) = superseded::find(&self.messages);
        if bytes / 4 >= tokens {
            superseded::clear(&mut self.messages, &found);
        }
    }

    /// One model reply. `None` if the user stopped it or it cannot fit.
    fn ask(&mut self, ui: &mut dyn Ui) -> Result<Option<Reply>, Error> {
        if self.meter.estimate(&self.messages) > self.limit * 3 / 4 {
            self.clear_superseded(0);
        }
        let cleared = cleared_now(&self.messages);
        let trimmed = trim(&mut self.messages, &self.meter, self.limit * 3 / 4, self.limit / 2);
        // Clearing output from earlier requests is routine. Say so only when it
        // can affect the answer.
        let size = self.limit / 1000;
        let problem = if trimmed.dropped > 0 {
            Some(format!(
                "This conversation no longer fits in the model's memory ({size}K tokens), so the oldest part was \
                 dropped. Use /compact to shorten the rest, /clear to start fresh, or raise --context."
            ))
        } else if cleared_now(&self.messages) > cleared {
            Some(format!(
                "This request needs more than the model's memory ({size}K tokens), so it is forgetting what it read \
                 first. For better results ask about fewer files at a time, or raise --context."
            ))
        } else {
            None
        };
        if let Some(problem) = problem
            && !std::mem::replace(&mut self.trim_noted, true)
        {
            ui.notice(&problem);
        }
        let used = self.meter.estimate(&self.messages);
        if used + 256 > self.limit {
            ui.notice("This request is too large for the model's context. Shorten it, or raise --context.");
            return Ok(None);
        }
        let mut retries = 2;
        let reply = loop {
            ui.waiting();
            let request = ChatRequest {
                model: &self.model,
                messages: &self.messages,
                tools: &self.tools,
                settings: &self.settings,
                max_reply: self.limit - used,
            };
            let result = self.client.chat(&request, &mut |piece| match piece {
                Piece::Thinking => ui.thinking(),
                Piece::Text(t) => ui.text(t),
            });
            ui.end_text();
            match result {
                Ok(reply) => break reply,
                Err((Error::Api(e), _)) if self.settings.think.is_some() && e.contains("does not support thinking") => {
                    self.settings.think = None;
                    ui.notice("This model cannot think first, so that setting is ignored.");
                }
                // Ollama rejects some malformed tool calls itself. Another try often works.
                Err((Error::Api(e), _)) if retries > 0 && e.to_lowercase().contains("tool call") => {
                    retries -= 1;
                    ui.notice("The model made a malformed tool call. Trying again.");
                }
                Err((e, partial)) => {
                    if !partial.trim().is_empty() {
                        self.push(Message::assistant(partial, vec![]), ui);
                    }
                    if e == Error::Interrupted {
                        ui.notice("Stopped.");
                        return Ok(None);
                    }
                    return Err(e);
                }
            }
        };
        self.meter.calibrate(&self.messages, reply.prompt_tokens);
        self.stats.replies += 1;
        self.stats.input_tokens += reply.prompt_tokens;
        self.stats.output_tokens += reply.reply_tokens;
        if !self.limit_known
            && let Ok(actual) = self.client.context_length(&self.model)
        {
            self.limit_known = true;
            self.limit = actual.unwrap_or(self.settings.context).min(self.settings.context);
            if self.limit < self.settings.context {
                ui.notice(&format!(
                    "Ollama is running this model with a context of {} instead of {}. If it was already loaded, \
                     run `ollama stop {}` and start again.",
                    self.limit, self.settings.context, self.model
                ));
            }
            self.toolbox.fit_context(self.limit);
        }
        Ok(Some(reply))
    }

    /// Runs one tool call. Returns the result for the model, and whether to stop.
    fn run(&mut self, call: &ToolCall, ui: &mut dyn Ui) -> (String, bool) {
        let prepared = request::parse(&call.function.name, &call.function.arguments)
            .and_then(|request| self.toolbox.prepare(request));
        let change = match prepared {
            Ok(Prepared::Done { summary, result }) => {
                ui.tool(&summary);
                return (result, false);
            }
            Ok(Prepared::NeedsApproval(change)) => change,
            Err(e) => {
                ui.tool(&format!("{} failed: {}", call.function.name, clip(e.lines().next().unwrap_or(""), 160)));
                return (format!("Error: {e}"), false);
            }
        };
        ui.preview(&change);
        let allowed = match &change {
            Pending::Write { .. } => self.allow_edits,
            Pending::Run { command } => self.allow_commands.contains(command),
        };
        if !allowed {
            match ui.approve(&change) {
                Approval::Yes => {}
                Approval::Always => match &change {
                    Pending::Write { .. } => self.allow_edits = true,
                    Pending::Run { command } => {
                        self.allow_commands.insert(command.clone());
                    }
                },
                Approval::No => {
                    return (
                        "The user declined this, so it was not done. Do not repeat it. \
                             You can still look at files and folders with read_file and search."
                            .into(),
                        false,
                    );
                }
                Approval::Stop => return ("The user declined this and stopped.".into(), true),
            }
        }
        match self.toolbox.commit(change) {
            Ok((summary, result)) => {
                ui.tool(&summary);
                (result, false)
            }
            Err(e) => {
                ui.tool(&format!("failed: {e}"));
                (format!("Error: {e}"), false)
            }
        }
    }

    fn push(&mut self, message: Message, ui: &mut dyn Ui) {
        let saved = match &mut self.session {
            Some(s) => s.append(&message),
            None => Session::create(&self.sessions, &self.project).and_then(|mut s| {
                s.append(&message)?;
                self.session = Some(s);
                Ok(())
            }),
        };
        if let Err(e) = saved {
            ui.notice(&format!("Could not save the conversation: {e}"));
        }
        self.messages.push(message);
    }
}

fn system_prompt(project: &Path, instructions: &str, extra: &str) -> String {
    let mut prompt = format!(
        "You are a coding agent working in a project folder on {}. You have no internet access.\n\
         - Use paths relative to the project folder, such as src/main.rs. Commands already run in that folder.\n\
         - Use the tools to do the task yourself. Do not tell the user to do it.\n\
         - Never guess what a file contains. Find it with search, then use read_file before editing.\n\
         - Change files with edit_file or write_file, never with shell commands such as sed.\n\
         - Make the smallest change that does what was asked.\n\
         - After changing code, check it with run_command, for example by running the tests.\n\
         - If a tool fails, read the error and try something different.\n\
         - Only say something works if a tool result showed it. When done, reply with a short summary.",
        if cfg!(target_os = "macos") { "macOS" } else { "Linux" }
    );
    let files = overview(project);
    if files.is_empty() {
        prompt.push_str("\n\nThe project folder is empty.");
    } else {
        prompt.push_str(&format!("\n\nFiles in the project when this chat started:\n{files}"));
    }
    prompt.push_str(instructions);
    if !extra.trim().is_empty() {
        prompt.push_str(&format!("\n\n{}", extra.trim()));
    }
    prompt
}
