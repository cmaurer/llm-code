use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use llm_code::agent::{Agent, End, Options, Ui};
use llm_code::commands::{self, Commands};
use llm_code::complete::Completion;
use llm_code::config::{self, Config, Settings, Think};
use llm_code::http::Address;
use llm_code::info;
use llm_code::ollama::{Client, Error};
use llm_code::text::visible;
use llm_code::ui::{Input, Terminal};

static INTERRUPT: AtomicBool = AtomicBool::new(false);

const CONFIG_FILE: &str = ".config/llm-code/config.toml";

const USAGE: &str = "\
llm-code: an offline coding agent powered by local Ollama models

Usage: llm-code [options]        chat in the current folder
       llm-code -p \"task\"        do one task and exit

Options:
  -p, --prompt <task>    Do one task. Edits and commands are refused without --yes
  -y, --yes              Approve every edit and command without asking
  -c, --continue         Continue the last conversation in this folder
  -m, --model <name>     Model to use
      --url <address>    Ollama address (default http://localhost:11434)
      --context <n>      Context size in tokens (default 8192)
      --think <on|off>   Let the model think first, or a level it knows, such as high
      --timeout <s>      Seconds before a command is stopped (default 120)
  -h, --help             Show this help
  -V, --version          Show the version

Settings file: ~/.config/llm-code/config.toml";

const HELP: &str = "\
@path           include a file in your message (Tab completes it)
!command        run a command yourself and show the model the result
/undo           reverse the file edits of the last request that made any
/model [name]   switch model until you exit
/think [on|off] let the model think first or not, until you exit
/compact [note] shorten the conversation to a summary; the note says what matters
/clear          start a new conversation
/info           show the settings in use and where they come from
/context        show how full the model's memory is
/help           show this help
/exit           leave (or Ctrl-D)
Ctrl-C stops the current reply or command.";

#[derive(Default)]
struct Args {
    prompt: Option<String>,
    yes: bool,
    resume: bool,
    model: Option<String>,
    url: Option<String>,
    context: Option<usize>,
    timeout: Option<u64>,
    think: Option<Think>,
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut args = Args::default();
    let mut list = std::env::args().skip(1);
    while let Some(arg) = list.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (arg, None),
        };
        let mut value = || inline.clone().or_else(|| list.next()).ok_or(format!("{flag} needs a value."));
        let number = |v: String| v.parse::<u64>().map_err(|_| format!("{v} is not a whole number."));
        match flag.as_str() {
            "-p" | "--prompt" => args.prompt = Some(value()?),
            "-y" | "--yes" => args.yes = true,
            "-c" | "--continue" => args.resume = true,
            "-m" | "--model" => args.model = Some(value()?),
            "--url" => args.url = Some(value()?),
            "--context" => args.context = Some(number(value()?)? as usize),
            "--think" => args.think = Some(Think::parse(&value()?)),
            "--timeout" => args.timeout = Some(number(value()?)?),
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("llm-code {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            _ => return Err(format!("Unknown option {flag}. See llm-code --help.")),
        }
    }
    Ok(Some(args))
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

extern "C" fn on_interrupt(_: libc::c_int) {
    INTERRUPT.store(true, Ordering::Relaxed);
}

fn run() -> Result<ExitCode, String> {
    let Some(args) = parse_args()? else { return Ok(ExitCode::SUCCESS) };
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

    let personal = home.join(".config/llm-code/commands");
    let client = Client::new(Address::parse(&config.ollama_url)?, &INTERRUPT);
    let mut ui = match args.prompt {
        Some(_) => Terminal::single_task(args.yes),
        None => {
            let completion = Completion { project: project.clone(), personal: personal.clone() };
            Terminal::interactive(args.yes, completion)?
        }
    };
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
    let options = Options {
        model,
        settings,
        command_timeout: Duration::from_secs(config.command_timeout),
        project: project.clone(),
        sessions: home.join(".local/share/llm-code/sessions"),
    };
    let mut agent = Agent::new(client, options, &INTERRUPT, &mut ui);
    if args.resume {
        match agent.resume() {
            Ok(0) => ui.notice("No earlier conversation in this folder, so this is a new one."),
            Ok(n) => ui.notice(&format!("Continuing your last conversation ({n} messages).")),
            Err(e) => return Err(format!("Could not open the last conversation: {e}")),
        }
    }
    if let Some(task) = args.prompt {
        if task.trim().is_empty() {
            return Err("The task is empty.".into());
        }
        let task = match commands::split(&task) {
            Some((name, arguments)) => Commands::load(&project, &personal).prompt(name, arguments)?,
            None => task,
        };
        let end = agent.turn(&task, &mut ui).map_err(|e| e.to_string())?;
        return Ok(if end == End::Finished { ExitCode::SUCCESS } else { ExitCode::FAILURE });
    }
    chat(&mut agent, &mut ui, &mut config, &project, &home, &personal, args.yes);
    Ok(ExitCode::SUCCESS)
}

fn chat(
    agent: &mut Agent,
    ui: &mut Terminal,
    config: &mut Config,
    project: &Path,
    home: &Path,
    personal: &Path,
    yes: bool,
) {
    let folder = match project.strip_prefix(home) {
        Ok(rest) => PathBuf::from("~").join(rest),
        Err(_) => project.to_path_buf(),
    };
    ui.say(&format!("llm-code · {} · {} · /help for commands", agent.model(), folder.display()));
    if yes {
        ui.notice("--yes is on: edits and commands run without asking.");
    }
    loop {
        let line = match ui.input("\n> ") {
            Input::Line(line) => line,
            Input::Cancel => {
                ui.notice("Press Ctrl-D to exit.");
                continue;
            }
            Input::Exit => return,
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        ui.remember(line);
        INTERRUPT.store(false, Ordering::Relaxed);
        if let Some(command) = line.strip_prefix('!') {
            match command.trim() {
                "" => ui.notice("Type a command after the !, such as !git status."),
                command => match agent.shell(command, ui) {
                    Ok(output) => {
                        ui.output(&output);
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
                let commands = Commands::load(project, personal);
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
            "/clear" => {
                agent.clear();
                ui.say("Started a new conversation.");
            }
            "/info" => show_info(agent, ui, config, project, home, yes),
            "/context" => show_usage(agent, ui),
            "/model" => {
                let chosen = match rest.trim() {
                    "" => choose_model(agent.client(), ui),
                    name => check_model(agent.client(), name).map(|()| name.to_string()),
                };
                match chosen {
                    Ok(model) => {
                        ui.say(&format!("Using {model}."));
                        let settings = settings_for(agent.client(), config, &model, ui);
                        agent.set_model(model, settings);
                    }
                    Err(e) => ui.notice(&e),
                }
            }
            _ => {
                // Read each time, so an edited command works right away.
                let message = match commands::split(line) {
                    Some((name, arguments)) => match Commands::load(project, personal).prompt(name, arguments) {
                        Ok(prompt) => prompt,
                        Err(e) => {
                            ui.notice(&format!("{e}\nSee /help for all commands."));
                            continue;
                        }
                    },
                    None => line.to_string(),
                };
                match agent.turn(&message, ui) {
                    Ok(_) => {}
                    Err(e @ (Error::NotRunning(_) | Error::Lost(_))) => {
                        ui.notice(&format!("{e}\nYour conversation is kept. Say \"continue\" to try again."));
                    }
                    Err(e) => ui.notice(&e.to_string()),
                }
                show_usage(agent, ui);
            }
        }
    }
}

fn show_info(agent: &Agent, ui: &mut Terminal, config: &Config, project: &Path, home: &Path, yes: bool) {
    let (used, limit) = agent.usage();
    let info = agent.client().show(agent.model()).ok();
    let mut rows = info::model_settings(config, agent.model(), agent.settings(), limit, info.as_ref());
    let approvals = match agent.approved() {
        _ if yes => "edits and commands run without asking  (--yes)".into(),
        (false, 0) => "asks before edits and commands".into(),
        (edits, commands) => {
            let edits = if edits { "edits run without asking" } else { "asks before edits" };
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
