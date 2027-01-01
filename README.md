# llm-code

A coding agent for the terminal that works offline. It uses local models through
[Ollama](https://ollama.com) to read, search and edit files and run commands in
your project, asking before it changes anything.

## Install

You need Rust, Ollama and at least one model that supports tools. Get these
while online:

    ollama pull lfm3:1.7b
    cargo install llm-code

After that, nothing needs a connection.

Ready-made binaries for macOS and Linux are attached to each
[release](https://github.com/cmaurer/llm-code/releases).

## Use

    cd your-project
    llm-code

    llm-code "fix the failing test"    # start the chat with a task
    llm-code -c                        # continue the last conversation here
    llm-code -r                        # choose an earlier conversation
    llm-code -p "explain src/main.rs"  # one task, then exit
    git diff | llm-code -p "review this"
    llm-code --help                    # all options

With `-p`, edits and commands are refused unless you allow them:

- `--permission-mode acceptEdits` allows edits but not commands. In a chat,
  commands still ask.
- `--yes` allows both. Only use it where nothing important can break.

For scripts, `--output-format json` prints the answer with details such as the
session ID and token counts, `--max-turns 5` limits how long the model may work,
and `--append-system-prompt "..."` adds instructions for that run.

Names follow Claude Code where the meaning is the same, so
`--dangerously-skip-permissions` works like `--yes`, for example.

In the chat:

- `@src/main.rs` includes that file in your message, so the model does not have
  to look for it. Tab completes the path. Use `@"my file.md"` for spaces.
- `!cargo test` runs a command yourself, without asking, and the model responds to
  the result. Press Ctrl-C to stop the response, or turn it off in the settings.
- `/diff` shows what changed since the last Git commit.
- `/undo` reverses the file edits of the last request that made any. Repeat it to
  go further back, until you exit. It does not reverse what commands did, and it
  changes nothing if one of the files was edited since.
- `/compact` replaces a long conversation with a short summary to free up context.
  Your requests, the edited files and the latest exchange are kept. Say what
  matters most with, for example, `/compact the parser bug`.
- `/think off` makes the model answer without thinking first, which is faster.
- `/resume` lists earlier conversations in this folder to continue one of them.
- `/init` lets the model write a `CLAUDE.md` that describes your project, for use
  in every later conversation. Check it, and add your own rules.
- `/status` shows the settings in use, such as the model, context and thinking, and
  where each one comes from.
- `/model` switches the model and makes it your default. Use `--model` to switch
  for one run only.
- `/clear`, `/context`, `/help` and `/exit` do what they say.
- Ctrl-C stops the current reply or command. Press it twice to exit.

## Your own commands

Save a prompt you use often as a Markdown file, and run it by name. Your Claude
Code commands and skills work here too:

| | In a project | Everywhere |
|---|---|---|
| Commands | `.claude/commands/review.md` | `~/.claude/commands/review.md` |
| Skills | `.claude/skills/review/SKILL.md` | `~/.claude/skills/review/SKILL.md` |
| Only for `llm-code` | `.llm-code/commands/review.md` | `~/.config/llm-code/commands/review.md` |

For example:

    ---
    description: Review one file for bugs
    argument-hint: [file]
    ---
    Read $0. List up to 5 likely bugs, each with its line number and a
    one-sentence reason. Do not change any files.

Then type `/review src/main.rs`, or run `llm-code -p "/review src/main.rs"`.

`$ARGUMENTS` stands for everything after the name, `$0` for the first word or
"quoted part", `$1` for the second, and so on. The header is optional. `/help`
lists all commands.

If two share a name, a skill is used before a command, and a personal one before
the project's. The folders only for `llm-code` come before all of these, so you can
keep a shorter version for small models there.

Differences from Claude Code:

- You run skills by name. The model does not choose them by itself.
- Many skills are too long for a small model. You are told when one takes more
  than half of the context.
- Commands that insert the output of a shell command with `` !`...` `` are refused.
- Header settings that change the model or allow tools are ignored, so edits and
  commands still ask.
- Your own command cannot replace a built-in one.

**Changed in 0.7:** `$1` used to be the first word and is now the second, as in
Claude Code. Change `$1` to `$0`, `$2` to `$1` and so on in your own commands.
Until then, a command with `$1` but no `$0` is skipped and `/help` says why.

## Settings

`~/.config/llm-code/config.toml`, all optional:

    model = "lfm3:1.7b"
    ollama_url = "http://localhost:11434"
    command_timeout = 120   # seconds
    context = 8192          # tokens; more uses more memory and is slower
    think = false           # true, false, or a level the model has, such as "high"
    keep_alive = "30m"      # how long the model stays in memory; -1 for always
    respond_to_bash_commands = true   # false: only show the model what !command printed

    [options]               # how the model picks its words
    temperature = 0.2

    # Settings for one model. These win over the general ones above.
    [models."lfm3:1.7b"]
    context = 16384
    think = true

    [models."lfm3:1.7b".options]
    temperature = 0.1

Anything you leave out is up to the model and Ollama, so start without
`[options]`: most models come with values chosen by their authors. The exception
is `temperature`: small models make more mistakes when it is high, so at most 0.2
is used unless you set it. The options
are `temperature`, `top_k`, `top_p`, `min_p`, `repeat_penalty`, `repeat_last_n`,
`seed` and `stop`. Setting `stop` replaces the model's own stop texts, which can
break a model that needs them. Ollama's documentation
[explains each one](https://docs.ollama.com/modelfile#parameter).

Thinking first can improve answers but takes longer. Switch it in the chat with
`/think on` and `/think off`, or for one run with `--think off`. Like
`--context`, this wins over the file.

The context is how much the model can keep in mind at once, including the files
it reads. If you are told its memory is full, ask about fewer files at a time or
raise `context`. `lfm3:1.7b` handles 16384 well on an 8 GB Mac.

## Instructions for the model

Put instructions for a project in `CLAUDE.md`. The same files as in Claude Code are
used, from general to specific:

- `~/.claude/CLAUDE.md`, for all your projects
- `CLAUDE.md` or `.claude/CLAUDE.md` in the project and the folders above it
- `CLAUDE.local.md` next to them, for what you do not want to share
- `AGENTS.md`, if there is no `CLAUDE.md` or `CLAUDE.local.md` in any of these folders

A file can include another with `@docs/style.md`. A project's files can only include
files from their own folder. `.claude/rules` and `CLAUDE.md` files in subfolders are
not used.

Keep them short: about 3,500 characters are used in total, and the files closest to
the project come first. You are told if something is left out. `/status` shows which
files are in use.

## Data

Conversations are saved in `~/.local/share/llm-code/sessions/`.

## Safety

- The app itself connects only to the Ollama address in your settings. Models
  that Ollama runs in its cloud are refused.
- File tools cannot leave the project folder.
- **Commands are not sandboxed.** A command you approve can do anything you can,
  including using the network. Read it before you approve it, and use `--yes`
  only where that is acceptable.
- Small models make mistakes. Use version control and review the diffs.

## Develop

    cargo test                                         # fast, no model needed
    cargo test --test live -- --ignored --nocapture    # real tasks on real models

See `docs/superpowers/specs/` for the design. macOS and Linux only.

### Releases

Versions follow [semantic versioning](https://semver.org). They are worked out
from commit messages on `main`, which use
[Conventional Commits](https://www.conventionalcommits.org):

| Commit message | Before 1.0 | From 1.0 |
|---|---|---|
| `fix: ...` | 0.1.0 to 0.1.1 | 1.0.0 to 1.0.1 |
| `feat: ...` | 0.1.0 to 0.2.0 | 1.0.0 to 1.1.0 |
| `feat!: ...` (breaking) | 0.1.0 to 0.2.0 | 1.0.0 to 2.0.0 |
| `docs:`, `ci:`, `test:`, `chore:` | no release | no release |

A release pull request collects the changes and updates the changelog. Merging
it publishes the release, its binaries and the crate on crates.io.

## License

MIT. See [LICENSE](LICENSE).
