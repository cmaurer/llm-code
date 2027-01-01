//! The command line. Names follow Claude Code where the meaning is the same.

use crate::config::Think;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Permissions {
    /// Ask before every edit and command.
    #[default]
    Ask,
    /// Edits run without asking, commands do not.
    Edits,
    All,
}

#[derive(Debug, Default, PartialEq)]
pub struct Args {
    /// What to do first, or the only thing to do with `print`.
    pub task: Option<String>,
    pub print: bool,
    pub permissions: Permissions,
    pub resume: bool,
    pub model: Option<String>,
    pub url: Option<String>,
    pub context: Option<usize>,
    pub timeout: Option<u64>,
    pub think: Option<Think>,
    pub help: bool,
    pub version: bool,
}

pub fn parse(list: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut args = Args::default();
    let mut tasks = Vec::new();
    let mut list = list;
    while let Some(arg) = list.next() {
        if arg == "--" {
            tasks.extend(list.by_ref());
            break;
        }
        if !arg.starts_with('-') || arg.contains(char::is_whitespace) && !arg.starts_with("--") {
            tasks.push(arg);
            continue;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (arg, None),
        };
        let mut value = || inline.clone().or_else(|| list.next()).ok_or(format!("{flag} needs a value."));
        let number = |v: String| v.parse::<u64>().map_err(|_| format!("{v} is not a whole number."));
        match flag.as_str() {
            // The task can come anywhere, so these do not take the next word.
            "-p" | "--print" | "--prompt" => {
                args.print = true;
                tasks.extend(inline);
            }
            "-y" | "--yes" | "--dangerously-skip-permissions" => args.permissions = Permissions::All,
            "--permission-mode" => {
                args.permissions = match value()?.as_str() {
                    "default" | "manual" => Permissions::Ask,
                    "acceptEdits" => Permissions::Edits,
                    "bypassPermissions" => Permissions::All,
                    other => {
                        return Err(format!(
                            "There is no permission mode {other}. Use default, acceptEdits or bypassPermissions."
                        ));
                    }
                }
            }
            "-c" | "--continue" => args.resume = true,
            "-m" | "--model" => args.model = Some(value()?),
            "--url" => args.url = Some(value()?),
            "--context" => args.context = Some(number(value()?)? as usize),
            "--think" => args.think = Some(Think::parse(&value()?)),
            "--timeout" => args.timeout = Some(number(value()?)?),
            "-h" | "--help" => args.help = true,
            "-v" | "-V" | "--version" => args.version = true,
            _ => return Err(format!("Unknown option {flag}. See llm-code --help.")),
        }
    }
    if tasks.len() > 1 {
        return Err(format!("There is more than one task: {}. Put the whole task in quotes.", tasks.join(", ")));
    }
    args.task = tasks.pop();
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(line: &[&str]) -> Result<Args, String> {
        parse(line.iter().map(|s| s.to_string()))
    }

    #[test]
    fn the_task_can_come_anywhere() {
        for line in [
            &["-p", "do it", "--model", "x"][..],
            &["-p", "--model", "x", "do it"],
            &["do it", "--model=x", "--print"],
            &["--prompt=do it", "-m", "x"],
            &["-p", "-m", "x", "--", "do it"],
        ] {
            let want = Args { task: Some("do it".into()), print: true, model: Some("x".into()), ..Default::default() };
            assert_eq!(read(line).unwrap(), want, "{line:?}");
        }
        assert_eq!(read(&["fix it"]).unwrap(), Args { task: Some("fix it".into()), ..Default::default() });
        assert_eq!(read(&["-p", "--", "-v"]).unwrap().task.as_deref(), Some("-v"));
        assert_eq!(read(&["-p", "- a list"]).unwrap().task.as_deref(), Some("- a list"));
        assert!(read(&["-p", "fix", "it"]).unwrap_err().contains("quotes"));
    }

    #[test]
    fn permissions_have_two_sets_of_names() {
        let mode = |line: &[&str]| read(line).unwrap().permissions;
        assert_eq!(mode(&[]), Permissions::Ask);
        assert_eq!(mode(&["--permission-mode", "acceptEdits"]), Permissions::Edits);
        for line in [&["-y"][..], &["--dangerously-skip-permissions"], &["--permission-mode=bypassPermissions"]] {
            assert_eq!(mode(line), Permissions::All);
        }
        assert!(read(&["--permission-mode", "plan"]).unwrap_err().contains("acceptEdits"));
        assert!(read(&["--permission-mode"]).unwrap_err().contains("needs a value"));
        assert!(read(&["-v"]).unwrap().version && read(&["-V"]).unwrap().version);
    }
}
