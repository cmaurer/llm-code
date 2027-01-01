mod common;

use std::fs;
use std::io::Write;
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};

use common::*;
use serde_json::json;

fn run(dir: &tempfile::TempDir, args: &[&str], env: &[(&str, &str)]) -> (Output, String) {
    let project = dir.path().join("p");
    fs::create_dir_all(&project).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_llm-code"))
        .args(args)
        .envs(env.iter().copied())
        .env("HOME", dir.path())
        .current_dir(project)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    (out, err)
}

fn script() -> Vec<Script> {
    vec![call("write_file", json!({"path": "new.txt", "content": "hi\n"})), text("Finished.")]
}

#[test]
fn single_task_needs_yes_to_change_anything() {
    let dir = tempfile::tempdir().unwrap();
    let made = dir.path().join("p/new.txt");
    let fake = serve(script());
    let (out, err) = run(&dir, &["-p", "x", "-m", "tiny:1b", "--url", &fake.url], &[]);
    assert!(out.status.success() && err.contains("Refused") && !made.exists(), "{err}");
    let fake = serve(script());
    let (out, err) = run(&dir, &["-p", "x", "-m", "tiny:1b", "--url", &fake.url, "--yes"], &[]);
    assert!(out.status.success(), "{err}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "Finished.\n");
    assert_eq!(fs::read_to_string(made).unwrap(), "hi\n");
}

#[test]
fn connects_only_to_the_configured_address() {
    let trap = TcpListener::bind("127.0.0.1:0").unwrap();
    trap.set_nonblocking(true).unwrap();
    let proxy = format!("http://{}", trap.local_addr().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let fake = serve(vec![text("ok")]);
    let names = ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"];
    let env: Vec<_> = names.iter().map(|n| (*n, proxy.as_str())).collect();
    let (out, err) = run(&dir, &["-p", "x", "-m", "tiny:1b", "--url", &fake.url], &env);
    assert!(out.status.success(), "{err}");
    assert!(trap.accept().is_err(), "something connected to the proxy");
    // And only one file is able to open connections at all.
    for entry in fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap() {
        let path = entry.unwrap().path();
        let text = fs::read_to_string(&path).unwrap();
        assert!(path.ends_with("http.rs") || !text.contains("std::net"), "{path:?}");
    }
}

#[test]
fn first_run_picks_the_only_usable_model_and_saves_it() {
    let dir = tempfile::tempdir().unwrap();
    let fake = serve(vec![text("ok")]);
    let (out, err) = run(&dir, &["-p", "x", "--url", &fake.url], &[]);
    assert!(out.status.success(), "{err}");
    let saved = fs::read_to_string(dir.path().join(".config/llm-code/config.toml")).unwrap();
    assert_eq!(saved, "model = \"tiny:1b\"\n");
}

#[test]
fn problems_are_explained() {
    let dir = tempfile::tempdir().unwrap();
    let fake = serve(vec![]);
    let fails = |args: &[&str], want: &str| {
        let (out, err) = run(&dir, args, &[]);
        assert!(!out.status.success() && err.contains(want), "{args:?}: {err}");
    };
    fails(&["-p", "x", "-m", "a", "--url", "http://127.0.0.1:1"], "ollama serve");
    fails(&["-p", "x", "-m", "far", "--url", &fake.url], "runs on Ollama's servers");
    fails(&["-p", "x", "-m", "notools:1b", "--url", &fake.url], "Models you can use: tiny:1b");
    fails(&["-p", "x", "-m", "gone", "--url", &fake.url], "not found");
    fails(&["--context", "abc"], "not a whole number");
    fails(&["--wat"], "Unknown option");
}

#[test]
fn saved_commands_become_the_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let personal = dir.path().join(".config/llm-code/commands");
    let project = dir.path().join("p/.llm-code/commands");
    let claude = dir.path().join(".claude/skills/explain");
    for folder in [&personal, &project, &claude] {
        fs::create_dir_all(folder).unwrap();
    }
    fs::write(claude.join("SKILL.md"), "Explain $ARGUMENTS.").unwrap();
    fs::write(dir.path().join(".claude/CLAUDE.md"), "Be kind.").unwrap();
    fs::write(project.join("review.md"), "---\ndescription: Review\n---\nReview $0 for $1.\n").unwrap();
    let fake = serve(vec![text("ok"), text("ok")]);
    let args = |task| ["-p", task, "-m", "tiny:1b", "--url", &fake.url].map(String::from);
    let run = |task| {
        let args = args(task);
        run(&dir, &args.iter().map(String::as_str).collect::<Vec<_>>(), &[])
    };
    let (out, err) = run("/review src/a.rs \"unsafe code\"");
    assert!(out.status.success(), "{err}");
    assert_eq!(fake.chats.lock().unwrap()[0]["messages"][1]["content"], "Review src/a.rs for unsafe code.");
    let (out, err) = run("/explain this");
    assert!(out.status.success(), "{err}");
    let sent = fake.chats.lock().unwrap()[1]["messages"].clone();
    assert_eq!(sent[1]["content"], "Explain this.");
    assert!(sent[0]["content"].as_str().unwrap().contains("Be kind."));
    let (out, err) = run("/revew x");
    assert!(!out.status.success() && err.contains("Unknown command /revew") && err.contains("/review"), "{err}");
}

#[test]
fn settings_reach_ollama() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join(".config/llm-code");
    fs::create_dir_all(&folder).unwrap();
    let fake = serve(vec![text("ok"), text("ok"), text("ok"), text("ok")]);
    let args = ["-p", "hi", "-m", "tiny:1b", "--url", &fake.url];
    let sent = |n: usize| fake.chats.lock().unwrap()[n].clone();

    run(&dir, &args, &[]);
    assert_eq!(sent(0)["options"]["temperature"], 0.2);
    assert_eq!(sent(0)["options"].as_object().unwrap().len(), 3); // with num_ctx and num_predict
    assert!(sent(0).get("think").is_none() && sent(0).get("keep_alive").is_none());

    let config = "keep_alive = \"30m\"\nthink = true\n[models.\"tiny:1b\"]\ncontext = 4096\nthink = false\n\
                  [models.\"tiny:1b\".options]\ntemperature = 0.5\n";
    fs::write(folder.join("config.toml"), config).unwrap();
    run(&dir, &args, &[]);
    assert_eq!((&sent(1)["think"], &sent(1)["keep_alive"]), (&false.into(), &"30m".into()));
    assert_eq!((&sent(1)["options"]["num_ctx"], &sent(1)["options"]["temperature"]), (&4096.into(), &0.5.into()));

    run(&dir, &[&args[..], &["--think", "high", "--context", "2048"]].concat(), &[]);
    assert_eq!((&sent(2)["think"], &sent(2)["options"]["num_ctx"]), (&"high".into(), &2048.into()));

    run(&dir, &["-p", "hi", "-m", "cool:1b", "--url", &fake.url], &[]);
    assert!(sent(3)["options"].get("temperature").is_none()); // its own is low enough
}

fn run_piped(dir: &tempfile::TempDir, args: &[&str], input: &[u8]) -> (Output, String) {
    let project = dir.path().join("p");
    fs::create_dir_all(&project).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_llm-code"))
        .args(args)
        .env("HOME", dir.path())
        .current_dir(project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    (out, err)
}

#[test]
fn piped_text_goes_with_the_task() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("p")).unwrap();
    fs::write(dir.path().join("p/a.txt"), "x").unwrap();
    let fake = serve(vec![text("ok"), text("ok"), text("ok")]);
    let sent = |n: usize| fake.chats.lock().unwrap()[n]["messages"].as_array().unwrap().clone();

    let (out, err) = run_piped(&dir, &["-p", "-m", "tiny:1b", "--url", &fake.url, "review"], b"see @a.txt\n");
    assert!(out.status.success(), "{err}");
    assert_eq!(
        sent(0)[1]["content"],
        "review\n\nThis is about the following text, which is complete:\n<input>\nsee @a.txt\n</input>"
    );
    assert_eq!(sent(0).len(), 2); // the mention was not typed by the user

    // Without a task, and even without -p, the text is the task.
    let (out, err) = run_piped(&dir, &["-m", "tiny:1b", "--url", &fake.url], b"explain it\n");
    assert!(out.status.success(), "{err}");
    assert_eq!(sent(1)[1]["content"], "explain it");

    let (out, err) = run_piped(&dir, &["-p", "sum up", "-m", "tiny:1b", "--url", &fake.url], &b"word ".repeat(100_000));
    assert!(out.status.success() && err.contains("middle part was left out"), "{err}");
    let size = sent(2)[1]["content"].as_str().unwrap().len();
    assert!((10_000..13_000).contains(&size), "{size}");

    let (out, err) = run_piped(&dir, &["-p", "-m", "tiny:1b", "--url", &fake.url], b" \n");
    assert!(!out.status.success() && err.contains("task is empty"), "{err}");
}

#[test]
fn accept_edits_still_refuses_commands() {
    let dir = tempfile::tempdir().unwrap();
    let mut script = script();
    script.insert(1, call("run_command", json!({"command": "touch ran"})));
    let fake = serve(script);
    let args = ["-p", "--permission-mode", "acceptEdits", "-m", "tiny:1b", "--url", &fake.url, "do it"];
    let (out, err) = run(&dir, &args, &[]);
    assert!(out.status.success() && err.contains("Refused"), "{err}");
    assert!(dir.path().join("p/new.txt").exists() && !dir.path().join("p/ran").exists());
}

#[test]
fn json_output_and_resuming_by_number() {
    let dir = tempfile::tempdir().unwrap();
    let fake = serve(vec![call("search", json!({"query": "x"})), text("The answer."), text("More."), text("Third.")]);
    let base = ["-p", "-m", "tiny:1b", "--url", &fake.url];
    let go = |more: &[&str]| run(&dir, &[&base[..], more].concat(), &[]);

    let (out, err) = go(&["first", "--output-format", "json", "--append-system-prompt", "Be brief."]);
    assert!(out.status.success(), "{err}");
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap(); // nothing else on stdout
    assert_eq!((&result["result"], &result["is_error"]), (&json!("The answer."), &json!(false)));
    assert_eq!((&result["num_turns"], &result["usage"]["input_tokens"]), (&json!(2), &json!(1000)));
    let system = fake.chats.lock().unwrap()[0]["messages"][0]["content"].as_str().unwrap().to_string();
    assert!(system.ends_with("\n\nBe brief."));

    std::thread::sleep(std::time::Duration::from_millis(15));
    go(&["second"]);
    let (out, err) = go(&["-r"]);
    assert!(!out.status.success() && err.contains("1. second") && err.contains("2. first"), "{err}");
    let (out, err) = go(&["-r", "2", "third"]);
    assert!(out.status.success() && err.contains("Continuing \"first\""), "{err}");
    assert!(fake.chats.lock().unwrap()[3]["messages"].to_string().contains("The answer."));
    let id = result["session_id"].as_str().unwrap();
    assert!(
        go(&["-r", "9"]).1.contains("no conversation 9")
            && dir.path().join(format!(".local/share/llm-code/sessions/{id}.jsonl")).exists()
    );

    let (out, _) = run(&dir, &["-p", "x", "-m", "gone", "--url", &fake.url, "--output-format", "json"], &[]);
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(!out.status.success() && result["is_error"] == true);
}

#[test]
fn max_turns_stops_a_task() {
    let dir = tempfile::tempdir().unwrap();
    let fake = serve(vec![call("search", json!({"query": "a"})), call("search", json!({"query": "b"})), text("no")]);
    let (out, err) = run(&dir, &["-p", "x", "-m", "tiny:1b", "--url", &fake.url, "--max-turns", "2"], &[]);
    assert!(!out.status.success() && err.contains("2 steps"), "{err}");
    assert_eq!(fake.chats.lock().unwrap().len(), 2);
}
