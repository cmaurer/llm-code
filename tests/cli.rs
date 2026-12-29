mod common;

use std::fs;
use std::net::TcpListener;
use std::process::{Command, Output};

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
    fs::create_dir_all(&personal).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::write(personal.join("review.md"), "personal").unwrap();
    fs::write(project.join("review.md"), "---\ndescription: Review\n---\nReview $1 for $2.\n").unwrap();
    let fake = serve(vec![text("ok")]);
    let args = |task| ["-p", task, "-m", "tiny:1b", "--url", &fake.url].map(String::from);
    let run = |task| {
        let args = args(task);
        run(&dir, &args.iter().map(String::as_str).collect::<Vec<_>>(), &[])
    };
    let (out, err) = run("/review src/a.rs \"unsafe code\"");
    assert!(out.status.success(), "{err}");
    assert_eq!(fake.chats.lock().unwrap()[0]["messages"][1]["content"], "Review src/a.rs for unsafe code.");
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
