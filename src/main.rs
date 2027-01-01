use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;

use llm_code::agent::{Agent, End, Options, STEP_LIMIT, Ui};
use llm_code::args::{self, Args, Permissions, Resume};
use llm_code::commands::{self, Commands};
use llm_code::complete::Completion;
use llm_code::config::{self, Config, Settings, Think};
use llm_code::diff;
use llm_code::http::Address;
use llm_code::info;
use llm_code::instructions;
use llm_code::ollama::{Client, Error};
use llm_code::piped;
use llm_code::session;
use llm_code::text::{clip, visible};
use llm_code::ui::{Input, Terminal};

static INTERRUPT: AtomicBool = AtomicBool::new(false);

const CONFIG_FILE: &str = ".config/llm-code/config.toml";

const USAGE: &str = "\
llm-code: an offline coding agent powered by local Ollama models

Usage: llm-code [options] [\"task\"]     chat in the current folder, starting with the task
       llm-code -p [options] \"task\"    do one task and exit
       command | llm-code -p \"task\"    do one task with the output of a command

Options:
  -p, --print            Do one task and exit. Edits and commands are refused, unless allowed below
  -c, --continue         Continue the last conversation in this folder
  -r, --resume [n]       Choose an earlier conversation, or continue number n of the list
  -m, --model <name>     Model to use this time
      --think <on|off>   Let the model think first, or a level it knows, such as high
      --context <n>      Context size in tokens (default 8192)
      --permission-mode <mode>
                         default: ask before edits and commands
                         acceptEdits: ask only before commands
                         bypassPermissions: never ask
  -y, --yes, --dangerously-skip-permissions
                         The same as --permission-mode bypassPermissions
      --append-system-prompt <text>
                         Add instructions for this run
      --max-turns <n>    Stop after this many replies of the model (default 25; a chat asks)
      --output-format <text|json>
                         With -p, print only the answer or also details as JSON
      --url <address>    Ollama address (default http://localhost:11434)
      --timeout <s>      Seconds before a command is stopped (default 120)
  -h, --help             Show this help
  -v, --version          Show the version

Settings file: ~/.config/llm-code/config.toml";

const MAX_SESSIONS: usize = 15;
const MAX_DIFF_LINES: usize = 400;

const HELP: &str = "\
@path           include a file in your message (Tab completes it)
!command        run a command yourself and let the model respond to the result
/diff           show what changed since the last Git commit
/undo           reverse the file edits of the last request that made any
/model [name]   switch model, also for the next time
/think [on|off] let the model think first or not, until you exit
/compact [note] shorten the conversation to a summary; the note says what matters
/resume [n]     continue an earlier conversation
/init           let the model write a CLAUDE.md with instructions for this project
/clear          start a new conversation (also /new)
/status         show the settings in use and where they come from
/context        show how full the model's memory is
/help           show this help
/exit           leave (or Ctrl-D, or Ctrl-C twice)
Ctrl-C stops the current reply or command.";

fn main() -> ExitCode {
    let args = match args::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let json = args.json;
    match run(args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("{e}");
            if json {
                println!("{}", json!({"type": "result", "is_error": true, "result": e}));
            }
            ExitCode::FAILURE
        }
    }
}

extern "C" fn on_interrupt(_: libc::c_int) {
    INTERRUPT.store(true, Ordering::Relaxed);
}

fn run(args: Args) -> Result<ExitCode, String> {
    if args.help {
        println!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    if args.version {
        println!("llm-code {}", env!("CARGO_PKG_VERSION"));
        return Ok(ExitCode::SUCCESS);
    }
    // Without a terminal to type in, there can only be one task.
    let piped = piped::is_piped();
    let single = args.print || piped;
    if args.json && !single {
        return Err("--output-format json only works with -p.".into());
    }
    let home = std::env::home_dir().filter(|h| h.is_absolute()).ok_or("Could not find your home folder.")?;
    let config_path = home.join(CONFIG_FILE);
    let mut config = Config::load(&config_path)?;
    let saved_model = config.model.is_some();
    config.model = args.model.or(config.model);
    config.ollama_url = args.url.unwrap_or(config.ollama_url);
    config.chosen.context = args.context;
    config.chosen.think = args.think;
    config.command_timeout = args.timeout.unwrap_or(config.command_timeout);
    config.check()?;
    let project = std::env::current_dir()
        .and_then(|d| d.canonicalize())
        .map_err(|e| format!("Could not open the current folder: {e}"))?;

    // SAFETY: the handler only stores to an atomic.
    unsafe { libc::signal(libc::SIGINT, on_interrupt as *const () as libc::sighandler_t) };

    let client = Client::new(Address::parse(&config.ollama_url)?, &INTERRUPT);
    let mut ui = if single {
        Terminal::single_task(args.permissions)
    } else {
        let completion = Completion { project: project.clone(), home: home.clone() };
        Terminal::interactive(args.permissions, completion)?
    };
    ui.quiet = args.json;
    let model = match config.model.clone() {
        Some(model) => {
            check_model(&client, &model)?;
            model
        }
        None => {
            let model = choose_model(&client, &mut ui)?;
            if !saved_model && let Err(e) = config::save_model(&config_path, &model) {
                ui.notice(&format!("Could not save your choice of model: {e}"));
            }
            model
        }
    };
    let settings = settings_for(&client, &config, &model, &mut ui);
    let mut input = String::new();
    if piped {
        // Three bytes make about one token. Half the context is left for the work.
        let slow = || eprintln!("Waiting for piped text. Press Ctrl-C to stop.");
        match piped::read(settings.context / 2 * 3, &INTERRUPT, slow)
            .map_err(|e| format!("Could not read the piped text: {e}"))?
        {
            Some((text, shortened)) => {
                input = text;
                if shortened {
                    ui.notice("The piped text is too long for the model, so its middle part was left out.");
                }
            }
            None => return Err("Stopped.".into()),
        }
    }
    let options = Options {
        model,
        settings,
        command_timeout: Duration::from_secs(config.command_timeout),
        project: project.clone(),
        home: home.clone(),
        sessions: home.join(".local/share/llm-code/sessions"),
        extra_prompt: args.extra_prompt,
        step_limit: args.max_turns.unwrap_or(STEP_LIMIT),
    };
    let mut agent = Agent::new(client, options, &INTERRUPT, &mut ui);
    match &args.resume {
        Resume::None => {}
        Resume::Latest => match agent.resume() {
            Ok(0) => ui.notice("No earlier conversation in this folder, so this is a new one."),
            Ok(n) => ui.notice(&format!("Continuing your last conversation ({n} messages).")),
            Err(e) => return Err(format!("Could not open the last conversation: {e}")),
        },
        Resume::Choose(wanted) => resume(&mut agent, &mut ui, wanted.as_deref(), !single)?,
    }
    if single {
        // Piped text alone is the task.
        let task = match args.task {
            Some(task) if !task.trim().is_empty() => task,
            _ => std::mem::take(&mut input),
        };
        if task.trim().is_empty() {
            return Err("The task is empty.".into());
        }
        let task = match commands::split(&task) {
            Some((name, arguments)) => {
                let prompt = Commands::load(&project, &home).prompt(name, arguments)?;
                check_size(&prompt, name, &agent, &mut ui);
                prompt
            }
            None => task,
        };
        let started = Instant::now();
        let end = agent.turn_with(&task, &input, &mut ui).map_err(|e| e.to_string())?;
        if args.json {
            let result = json!({
                "type": "result",
                "is_error": end != End::Finished,
                "result": agent.answer(),
                "model": agent.model(),
                "session_id": agent.session_id(),
                "num_turns": agent.stats.replies,
                "duration_ms": started.elapsed().as_millis() as u64,
                "usage": {"input_tokens": agent.stats.input_tokens, "output_tokens": agent.stats.output_tokens},
            });
            println!("{result}");
        }
        return Ok(if end == End::Finished { ExitCode::SUCCESS } else { ExitCode::FAILURE });
    }
    let setup = Setup { project: &project, home: &home, permissions: args.permissions };
    chat(&mut agent, &mut ui, &mut config, setup, args.task);
    Ok(ExitCode::SUCCESS)
}

/// What stays the same for a whole chat.
#[derive(Clone, Copy)]
struct Setup<'a> {
    project: &'a Path,
    home: &'a Path,
    permissions: Permissions,
}

fn chat(agent: &mut Agent, ui: &mut Terminal, config: &mut Config, setup: Setup, mut task: Option<String>) {
    let Setup { project, home, permissions } = setup;
    let folder = match project.strip_prefix(home) {
        Ok(rest) => PathBuf::from("~").join(rest),
        Err(_) => project.to_path_buf(),
    };
    ui.say(&format!("llm-code · {} · {} · /help for commands", agent.model(), folder.display()));
    match permissions {
        Permissions::Ask => {}
        Permissions::Edits => ui.notice("Edits run without asking. Commands still ask."),
        Permissions::All => ui.notice("Edits and commands run without asking."),
    }
    let mut leaving = false;
    loop {
        let line = match task.take() {
            Some(task) => {
                ui.say(&format!("\n> {}", visible(&task)));
                task
            }
            None => match ui.input("\n> ") {
                Input::Line(line) => line,
                Input::Cancel if leaving => return,
                Input::Cancel => {
                    leaving = true;
                    ui.notice("Press Ctrl-C again to exit.");
                    continue;
                }
                Input::Exit => return,
            },
        };
        leaving = false;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        ui.remember(line);
        INTERRUPT.store(false, Ordering::Relaxed);
        if let Some(command) = line.strip_prefix('!') {
            match command.trim() {
                "" => ui.notice("Type a command after the !, such as !git status."),
                command => match agent.shell(command, config.respond_to_bash_commands, ui) {
                    Ok(output) => {
                        ui.output(&output);
                        // After Ctrl-C, the user wants to go on with something else.
                        if config.respond_to_bash_commands && !INTERRUPT.load(Ordering::Relaxed) {
                            let end = agent.respond(ui);
                            report(end, ui);
                        }
                        show_usage(agent, ui);
                    }
                    Err(e) => ui.notice(&e),
                },
            }
            continue;
        }
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        match word {
            "/undo" => match agent.undo() {
                Ok(done) => done.iter().for_each(|d| ui.say(&visible(d))),
                Err(e) => ui.notice(&e),
            },
            "/exit" | "/quit" => return,
            "/help" => {
                ui.say(HELP);
                let commands = Commands::load(project, home);
                if !commands.list.is_empty() {
                    ui.say(&format!("\nYour commands:\n{}", visible(&commands.describe())));
                }
                for problem in commands.problems {
                    ui.notice(&problem);
                }
            }
            "/compact" => {
                match agent.compact(rest.trim(), ui) {
                    Ok(Some((before, after))) => ui.say(&format!(
                        "Shortened the conversation from about {:.1}K to {:.1}K tokens.",
                        before as f64 / 1000.0,
                        after as f64 / 1000.0
                    )),
                    Ok(None) => ui.say("The conversation is already short, so nothing was changed."),
                    Err(Error::Interrupted) => ui.notice("Stopped. Nothing was changed."),
                    Err(e) => ui.notice(&format!("{e}\nNothing was changed.")),
                }
                show_usage(agent, ui);
            }
            "/think" => {
                if !rest.trim().is_empty() {
                    let think = Think::parse(rest);
                    let values = agent.client().show(agent.model()).map(|m| m.thinking).unwrap_or_default();
                    if let Some(problem) = think.problem(&values) {
                        ui.notice(&problem);
                        continue;
                    }
                    // Also for other models chosen later in this chat.
                    config.chosen.think = Some(think.clone());
                    agent.set_think(Some(think));
                }
                let now = agent.settings().think.as_ref().map_or("the model's default".into(), Think::to_string);
                ui.say(&format!("Thinking: {now}."));
            }
            "/diff" => match diff::changes(project) {
                Ok(text) if text.is_empty() => ui.say("Nothing has changed since the last commit."),
                Ok(text) => ui.diff(&text, MAX_DIFF_LINES),
                Err(e) => ui.notice(&e),
            },
            "/resume" => {
                let wanted = Some(rest.trim()).filter(|r| !r.is_empty());
                if let Err(e) = resume(agent, ui, wanted, true) {
                    ui.notice(&e);
                }
            }
            "/init" => match instructions::existing(project) {
                Some(file) => ui.notice(&format!("This project already has {file}. Ask for changes to it instead.")),
                None => match agent.init(ui) {
                    Ok(true) => {
                        ui.say("CLAUDE.md is used from the next start. Check it, and add your own rules, such as how you want code written.")
                    }
                    Ok(false) => {}
                    Err(Error::Interrupted) => ui.notice("Stopped."),
                    Err(e) => ui.notice(&e.to_string()),
                },
            },
            "/clear" | "/new" | "/reset" => {
                agent.clear();
                ui.say("Started a new conversation.");
            }
            "/status" | "/info" => show_status(agent, ui, config, setup),
            "/context" => show_usage(agent, ui),
            "/model" => {
                let chosen = match rest.trim() {
                    "" => choose_model(agent.client(), ui),
                    name => check_model(agent.client(), name).map(|()| name.to_string()),
                };
                match chosen {
                    Ok(model) => {
                        match config::save_model(&home.join(CONFIG_FILE), &model) {
                            Ok(()) => ui.say(&format!("Using {model}, also for the next time.")),
                            Err(e) => ui.notice(&format!("Using {model}, but it could not be saved: {e}")),
                        }
                        let settings = settings_for(agent.client(), config, &model, ui);
                        agent.set_model(model, settings);
                    }
                    Err(e) => ui.notice(&e),
                }
            }
            _ => {
                // Read each time, so an edited command works right away.
                let message = match commands::split(line) {
                    Some((name, arguments)) => match Commands::load(project, home).prompt(name, arguments) {
                        Ok(prompt) => {
                            check_size(&prompt, name, agent, ui);
                            prompt
                        }
                        Err(e) => {
                            ui.notice(&format!("{e}\nSee /help for all commands."));
                            continue;
                        }
                    },
                    None => line.to_string(),
                };
                let end = agent.turn(&message, ui);
                report(end, ui);
                show_usage(agent, ui);
            }
        }
    }
}

fn report(end: Result<End, Error>, ui: &mut Terminal) {
    match end {
        Ok(_) => {}
        Err(e @ (Error::NotRunning(_) | Error::Lost(_))) => {
            ui.notice(&format!("{e}\nYour conversation is kept. Say \"continue\" to try again."));
        }
        Err(e) => ui.notice(&e.to_string()),
    }
}

/// Warns about a command that is too long for the model. Many skills are
/// written for models with far more context.
fn check_size(prompt: &str, name: &str, agent: &Agent, ui: &mut Terminal) {
    let (tokens, limit) = (prompt.len() / 4, agent.usage().1);
    if tokens > limit / 2 {
        ui.notice(&format!(
            "/{name} is long: about {:.1}K tokens of the {:.1}K the model can hold. It may not follow all of it.",
            tokens as f64 / 1000.0,
            limit as f64 / 1000.0
        ));
    }
}

/// Continues an earlier conversation: the one `wanted`, or the one the user picks.
fn resume(agent: &mut Agent, ui: &mut Terminal, wanted: Option<&str>, can_ask: bool) -> Result<(), String> {
    let list = agent.saved(MAX_SESSIONS).map_err(|e| format!("Could not read the saved conversations: {e}"))?;
    if list.is_empty() {
        return Err("There are no earlier conversations in this folder.".into());
    }
    let chosen = match wanted {
        Some(wanted) => match session::find(&list, wanted) {
            Some(saved) => saved,
            None => {
                return Err(format!("There is no conversation {wanted}. Choose from:\n{}", session::describe(&list)));
            }
        },
        None if !can_ask => {
            return Err(format!("Choose a conversation with --resume <number>:\n{}", session::describe(&list)));
        }
        None => {
            ui.say(&visible(&session::describe(&list)));
            loop {
                match ui.input("Number (Enter for none): ") {
                    Input::Line(l) if l.trim().is_empty() => return Ok(()),
                    Input::Line(l) => {
                        if let Some(saved) = session::find(&list, l.trim()) {
                            break saved;
                        }
                    }
                    _ => return Ok(()),
                }
            }
        }
    };
    let count = agent.resume_from(chosen).map_err(|e| format!("Could not open that conversation: {e}"))?;
    ui.notice(&format!("Continuing \"{}\" ({count} messages).", visible(&clip(chosen.first.trim(), 60))));
    Ok(())
}

fn show_status(agent: &Agent, ui: &mut Terminal, config: &Config, setup: Setup) {
    let Setup { project, home, permissions, .. } = setup;
    let (used, limit) = agent.usage();
    let info = agent.client().show(agent.model()).ok();
    let mut rows = info::model_settings(config, agent.model(), agent.settings(), limit, info.as_ref());
    let approvals = match agent.approved() {
        _ if permissions == Permissions::All => "edits and commands run without asking  (chosen for this run)".into(),
        (_, 0) if permissions == Permissions::Edits => "edits run without asking  (chosen for this run)".into(),
        (false, 0) => "asks before edits and commands".into(),
        (edits, commands) => {
            let edits = if edits || permissions == Permissions::Edits {
                "edits run without asking"
            } else {
                "asks before edits"
            };
            format!("{edits}; {commands} commands always allowed until you exit")
        }
    };
    let file = home.join(CONFIG_FILE);
    let missing = if file.exists() { "" } else { "  (not created yet)" };
    let mut add = |name: &str, value: String| rows.push((name.into(), value));
    add("in use", format!("about {used} of {limit} tokens"));
    add("approvals", approvals);
    add("command_timeout", format!("{} seconds", config.command_timeout));
    add("ollama_url", config.ollama_url.clone());
    let instructions = if agent.instructions.is_empty() { "none".into() } else { agent.instructions.join(", ") };
    add("instructions", instructions);
    add("project", project.display().to_string());
    add("settings file", format!("{}{missing}", file.display()));
    add("version", env!("CARGO_PKG_VERSION").into());
    ui.say(&visible(&info::table(&rows)));
    if info.is_none() {
        ui.notice("Ollama did not answer, so the model's own settings are missing here.");
    }
}

fn show_usage(agent: &Agent, ui: &mut Terminal) {
    let (used, limit) = agent.usage();
    let hint = if used > limit * 3 / 5 { "; /compact frees space" } else { "" };
    ui.tool(&format!("[about {:.1}K of {:.1}K context used{hint}]", used as f64 / 1000.0, limit as f64 / 1000.0));
}

/// Installed models that run here and can call tools.
fn usable_models(client: &Client) -> Result<Vec<String>, String> {
    let mut usable = Vec::new();
    for name in client.models().map_err(|e| e.to_string())? {
        if client.show(&name).is_ok_and(|m| m.tools && !m.cloud) {
            usable.push(name);
        }
    }
    Ok(usable)
}

fn installed(client: &Client) -> String {
    match usable_models(client) {
        Ok(models) if !models.is_empty() => format!("Models you can use: {}", models.join(", ")),
        _ => "No usable model is installed. While online, get one with `ollama pull <model>`; \
              it must support tools."
            .into(),
    }
}

fn check_model(client: &Client, model: &str) -> Result<(), String> {
    match client.show(model) {
        Ok(m) if m.cloud => Err(format!(
            "{model} runs on Ollama's servers, not on this machine, so it would send your code away.\n{}",
            installed(client)
        )),
        Ok(m) if !m.tools => Err(format!("{model} does not support tools.\n{}", installed(client))),
        Ok(_) => Ok(()),
        Err(Error::Api(e)) => Err(format!("{e}\n{}", installed(client))),
        Err(e) => Err(e.to_string()),
    }
}

/// The settings for `model`. Warns about a thinking setting that Ollama would
/// silently ignore.
fn settings_for(client: &Client, config: &Config, model: &str, ui: &mut Terminal) -> Settings {
    let mut settings = config.settings(model);
    let info = client.show(model).ok();
    settings.limit_temperature(info.as_ref().and_then(|i| i.temperature()));
    if let Some(think) = &settings.think
        && let Some(problem) = info.and_then(|i| think.problem(&i.thinking))
    {
        ui.notice(&problem);
    }
    settings
}

fn choose_model(client: &Client, ui: &mut Terminal) -> Result<String, String> {
    let models = usable_models(client)?;
    match &models[..] {
        [] => return Err(installed(client)),
        [only] => return Ok(only.clone()),
        _ => {}
    }
    ui.say("Which model do you want to use?");
    for (i, m) in models.iter().enumerate() {
        ui.say(&format!("  {}. {m}", i + 1));
    }
    loop {
        match ui.input("Number: ") {
            Input::Line(l) => {
                if let Some(m) = l.trim().parse::<usize>().ok().and_then(|n| models.get(n.wrapping_sub(1))) {
                    return Ok(m.clone());
                }
            }
            _ => return Err("No model chosen. Pick one with --model <name>.".into()),
        }
    }
}
