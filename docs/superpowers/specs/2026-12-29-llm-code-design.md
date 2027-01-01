# llm-code: design

Status: awaiting approval

Items marked **(call)** are proposals made while writing this, not things the
user asked for.

## Intent

A coding agent for the terminal, similar to Claude Code, written in Rust and
powered by local Ollama models. The reason for building it is **working
offline**: it must be useful on this laptop with no internet connection.

## Goals

- Chat in a project folder. The agent reads, searches and edits files and runs
  commands to complete a task.
- Every feature of the app itself works with no internet connection.
- Works acceptably with ~2B-parameter models on an 8 GB M2.
- The user stays in control: edits and commands need approval.

## Non-goals (first version)

Full-screen interface, subagents, MCP, hooks, skills, web tools, image input,
cloud model providers, Windows support, downloading models from inside the app.

## Anti-goals

These would make it a failure even if it technically works:

- Any network request by the app other than to the configured Ollama address.
  No telemetry, no update checks.
- Changing files or running commands without the user knowing.
- Spending the model's limited context on features rather than on code.
- Claiming an edit or command succeeded when it did not.

## Constraints and measurements

Machine: Apple M2, 8 GB memory, Ollama 0.40.26, Rust 1.101.

| | lfm3:1.7b | minicpm5-2b |
|---|---|---|
| Native tool calls | yes | yes |
| Simulated one-line bug fix (one run) | passed | passed |
| Generation speed | ~45 tok/s | ~54 tok/s |
| Prompt reading speed | ~800 tok/s | ~380-470 tok/s |
| Memory reported, 8K context | 1.72 GB | 1.81 GB |
| Memory reported, 16K context requested | 1.79 GB | 2.17 GB |

- A ~9,500-token prompt took 12 s (lfm3) and 27 s (minicpm5) in total. Prompt
  size is the main source of delay, so prompts must stay short.
- The machine had 9.3 GB of swap in use during measurement, so memory is
  already tight.
- For lfm3, Ollama reported an 8,192 context when 16,384 was requested. The app
  must not assume it gets the context it asks for.
- Reliability on long, multi-step tasks is untested.

## Approaches considered

- **A. Lean agent (picked by the user).** Scrolling terminal chat, few tools,
  Ollama's native tool calling. Best fit for small models; fewer features.
- **B. Text-based edits.** The model writes edit blocks as plain text. Works
  with models lacking tool support; weaker at exploring and running commands.
- **C. Closer Claude Code match.** Full-screen, subagents, MCP, hooks. Most
  familiar; its instructions use context that small models need for code, and
  it is a much bigger build.

A was picked because both installed models already handle its core loop.

## What using it looks like

    $ llm-code
    llm-code · lfm3:1.7b · 8K context · ~/Projects/demo
    > the add function returns the wrong result, fix it

      read src/main.rs (7 lines)
    The bug is that add subtracts. Fixing it.

      edit src/main.rs
      -     a - b
      +     a + b
      Apply? [y]es  [n]o  [a]lways this session: y

    Fixed: add now returns a + b.
    [2.1K / 8K context]
    >

Text streams as it is generated. Thinking is shown as a dim "thinking..."
indicator, not printed. Ctrl-C stops the current response or command and
returns to the prompt; Ctrl-D exits.

**(call)** `llm-code -p "task"` runs one task and exits, for scripts. Without a
terminal to ask, edits and commands are refused unless `--yes` is given.

## Tools

| Tool | Behaviour | Approval |
|---|---|---|
| `read_file` | Returns numbered lines, capped, with optional start line | no |
| `search` | Finds file names or text; respects `.gitignore`; capped | no |
| `edit_file` | Replaces one piece of text in a file | yes, shows diff |
| `write_file` | Creates or replaces a whole file | yes, shows diff |
| `run_command` | Runs a shell command in the project folder | yes, shows command |

- **File scope (call):** file tools only touch paths inside the project folder,
  after resolving symlinks. Approved shell commands are not sandboxed, and the
  README says so.
- **"Always" (call):** covers all edits, or that exact command, until exit. It is
  never saved to disk.
- **Edits:** try an exact match first, then a match ignoring line-number prefixes
  and trailing/leading whitespace. A match must be unique. Otherwise nothing is
  changed and the model gets an error with the closest lines.
- **Stale files:** an edit is refused if the file changed since the model read
  it; the model is told to read it again.
- **Commands:** time out after 120 s by default, killing the whole process
  group. Long output keeps its beginning and end. The exit code is always
  reported to the model.
- Search is built in, so the user does not need ripgrep installed.

## Agent loop

1. Send system prompt, history and tool definitions to Ollama `/api/chat`,
   streaming.
2. If the reply has tool calls, validate, get approval, run them in order, add
   results to history and repeat.
3. If it has none, show the answer and return to the prompt.

Handling for small models:

- **Malformed calls:** repair common problems (tool call written as JSON in the
  text, arguments sent as a string, wrong scalar types). If repair fails, return
  a short error naming the expected arguments.
- **Repeated calls:** the same call three times in a row stops the turn and
  asks the user.
- **Step limit (call):** 25 steps per message, then ask whether to continue.
- **Declined actions** are reported to the model as declined, not as errors.

## Context management

- Default context is 8,192 tokens, configurable. The app reads the actual
  allocated size from Ollama and uses the smaller figure.
- System prompt plus tool definitions should stay under ~1,000 tokens.
- Usage is tracked with the token counts Ollama returns.
- At ~75% full, old tool results are replaced with one-line stubs, oldest first.
  If that is not enough, oldest whole exchanges are dropped. The system prompt
  and the current request are always kept. The user sees a notice.
- **(call)** No model-written summaries in the first version: they are slow and
  unreliable at this model size.

## Project instructions, sessions, config

- Claude Code is the interface: a feature that exists here uses its names, files
  and behavior. Features may be left out. Changed 2027-01-01.
- `CLAUDE.md` files are added to the system prompt, found as in Claude Code, with
  `AGENTS.md` used where there are none. They are truncated with a warning beyond
  ~1,000 tokens in total, keeping those closest to the project.
- Sessions are saved as JSON Lines under `~/.local/share/llm-code/sessions/`,
  readable only by the user. `llm-code --continue` resumes the latest one for the
  current folder.
- Config is `~/.config/llm-code/config.toml`: model, Ollama address, context
  size, command timeout. Command-line flags override it.
- Commands: `/model`, `/clear`, `/context`, `/help`, `/exit`.
- First run with no model configured: use the only tool-capable installed model,
  or ask the user to pick from the list and save the choice.

## Errors

- Ollama not running: say so and suggest `ollama serve`. Do not start it.
- No models installed: explain that one must be pulled while online.
- Model without tool support: say so and list installed models that have it.
- Connection lost mid-response: keep the session and let the user retry.

## Testing

- Unit tests for edit matching, path scope, call repair, context trimming and
  output truncation.
- Agent loop tests against a scripted fake Ollama server, so they are fast and
  need no model.
- A separate, opt-in check that runs real tasks against the installed models and
  reports the pass rate. It is not part of the normal test run.
- An offline check: a test confirms the app connects only to the configured
  address.

## Done when

- Both installed models complete a real read-edit-verify bug fix in a sample
  Rust project.
- It works with Wi-Fi off.
- All normal tests pass.

## Left to the builder

Module layout, crate choices, exact prompt wording, colours, exact caps on
output, and the format of session records. Prefer few dependencies. All
dependencies must be fetched once while online; builds after that work offline.
