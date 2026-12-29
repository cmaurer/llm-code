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

    llm-code -c                      # continue the last conversation here
    llm-code -p "explain src/main.rs"  # one task, then exit
    llm-code --help                  # all options

With `-p`, edits and commands are refused unless you add `--yes`.

In the chat: `/model`, `/clear`, `/context`, `/help`, `/exit`. Ctrl-C stops the
current reply or command.

## Settings

`~/.config/llm-code/config.toml`, all optional:

    model = "lfm3:1.7b"
    ollama_url = "http://localhost:11434"
    context = 8192          # tokens; more uses more memory and is slower
    command_timeout = 120   # seconds

The context is how much the model can keep in mind at once, including the files
it reads. If you are told its memory is full, ask about fewer files at a time or
raise `context`. `lfm3:1.7b` handles 16384 well on an 8 GB Mac.

Put project-specific instructions in `AGENTS.md` (or `CLAUDE.md`). Keep them
short: about the first 3,500 characters are used.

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
