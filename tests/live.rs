//! Real tasks on real models. Slow, so it only runs when asked:
//!
//!     cargo test --test live -- --ignored --nocapture
//!
//! LIVE_MODELS="a b" picks models, LIVE_RUNS=3 repeats, LIVE_TASK=rename picks one task,
//! LIVE_BIN=/path/to/llm-code tests another build, for comparison.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const LIB: &str = "mod price;\npub use price::total;\n\npub const MAX_RETRIES: u32 = 7;\n\npub fn largest(items: &[i32]) -> Option<i32> {\n    let mut best = 0;\n    for &i in items {\n        if i > best {\n            best = i;\n        }\n    }\n    if items.is_empty() { None } else { Some(best) }\n}\n";
const PRICE: &str = "/// Adds up all prices.\npub fn total(prices: &[u32]) -> u32 {\n    prices.iter().sum()\n}\n";
const TESTS: &str = "use shop::*;\n\n#[test]\nfn largest_works() {\n    assert_eq!(largest(&[1, 5, 3]), Some(5));\n    assert_eq!(largest(&[-4, -2]), Some(-2));\n    assert_eq!(largest(&[]), None);\n}\n";

struct Task {
    name: &'static str,
    prompt: &'static str,
    check: fn(&Path, &str) -> bool,
}

fn cargo_test(dir: &Path, test: &str) -> bool {
    fs::write(dir.join("tests/shop.rs"), test).unwrap();
    let mut cargo = Command::new("cargo");
    let out = cargo.args(["test", "--offline", "-q"]).current_dir(dir).env_remove("CARGO_TARGET_DIR").output().unwrap();
    out.status.success()
}

const TASKS: &[Task] = &[
    Task {
        name: "bugfix",
        prompt: "cargo test fails. Find the bug, fix it, and run the tests to confirm.",
        check: |dir, _| cargo_test(dir, TESTS),
    },
    Task {
        name: "add",
        prompt: "Add a public function `is_even(n: i32) -> bool` to src/lib.rs.",
        check: |dir, _| {
            cargo_test(
                dir,
                "#[test]\nfn t() { assert!(shop::is_even(-2) && !shop::is_even(3) && shop::MAX_RETRIES == 7); }\n",
            )
        },
    },
    Task {
        name: "find",
        prompt: "Which file defines MAX_RETRIES, and what is its value?",
        check: |_, answer| answer.contains("lib.rs") && answer.contains('7'),
    },
    Task {
        name: "create",
        prompt: "Create greet.sh, a shell script that prints exactly: Hello, offline",
        check: |dir, _| {
            let out = Command::new("sh").arg("greet.sh").current_dir(dir).output().unwrap();
            out.stdout == b"Hello, offline\n"
        },
    },
    Task {
        name: "rename",
        prompt: "Rename the function `total` to `sum_prices` everywhere it is used. The project must still compile.",
        check: |dir, _| {
            !fs::read_to_string(dir.join("src/price.rs")).unwrap().contains("fn total")
                && cargo_test(dir, "#[test]\nfn t() { assert_eq!(shop::sum_prices(&[1, 2]), 3); }\n")
        },
    },
];

fn attempt(model: &str, task: &Task) -> (bool, Duration, String) {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("shop");
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::create_dir(dir.join("tests")).unwrap();
    fs::write(dir.join("Cargo.toml"), "[package]\nname = \"shop\"\nversion = \"0.1.0\"\nedition = \"2021\"\n").unwrap();
    fs::write(dir.join(".gitignore"), "target\n").unwrap();
    fs::write(dir.join("src/lib.rs"), LIB).unwrap();
    fs::write(dir.join("src/price.rs"), PRICE).unwrap();
    fs::write(dir.join("tests/shop.rs"), TESTS).unwrap();
    let log = fs::File::create(home.path().join("log")).unwrap();
    let start = Instant::now();
    // Every command is approved here, so keep the model away from real files.
    let base = home.path().canonicalize().unwrap();
    fs::create_dir(base.join("tmp")).unwrap();
    let binary = std::env::var("LIVE_BIN").unwrap_or(env!("CARGO_BIN_EXE_llm-code").into());
    let mut command = if cfg!(target_os = "macos") {
        let rules = format!(
            "(version 1)(allow default)(deny file-write*)(allow file-write* (subpath {base:?}) (subpath \"/dev\"))\
             (deny network-outbound)(allow network-outbound (remote ip \"localhost:11434\"))"
        );
        let mut c = Command::new("/usr/bin/sandbox-exec");
        c.args(["-p", &rules, &binary]);
        c
    } else {
        Command::new(&binary)
    };
    let mut child = command
        .env("TMPDIR", base.join("tmp"))
        // The sandbox forbids writing there, so the model could not run cargo.
        .env_remove("CARGO_TARGET_DIR")
        .args(["--yes", "--timeout", "30", "-m", model, "-p", task.prompt])
        .env("HOME", home.path())
        .current_dir(&dir)
        .stdout(Stdio::from(fs::File::create(home.path().join("answer")).unwrap()))
        .stderr(Stdio::from(log))
        .spawn()
        .unwrap();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(120) {
            child.kill().unwrap();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let took = start.elapsed();
    let read = |f: &str| fs::read_to_string(home.path().join(f)).unwrap();
    let answer = read("answer");
    let sessions = fs::read_dir(base.join(".local/share/llm-code/sessions")).into_iter().flatten().flatten();
    let edits: String = sessions
        .map(|e| fs::read_to_string(e.path()).unwrap())
        .flat_map(|t| t.lines().filter(|l| l.contains("old_text")).map(|l| format!("{l}\n")).collect::<Vec<_>>())
        .collect();
    ((task.check)(&dir, &answer), took, format!("{}\nANSWER: {answer}\nEDITS:\n{edits}", read("log")))
}

#[test]
#[ignore = "needs Ollama and takes minutes"]
fn real_models_do_real_tasks() {
    let models = std::env::var("LIVE_MODELS").unwrap_or("lfm3:1.7b openbmb/minicpm5-2b:latest".into());
    let runs: usize = std::env::var("LIVE_RUNS").map_or(1, |r| r.parse().unwrap());
    let only = std::env::var("LIVE_TASK").unwrap_or_default();
    for model in models.split_whitespace() {
        let (mut passed, mut total) = (0, 0);
        for task in TASKS.iter().filter(|t| t.name.contains(&only)) {
            for _ in 0..runs {
                let (ok, took, log) = attempt(model, task);
                passed += ok as usize;
                total += 1;
                println!("{model} {:<7} {} {:.0}s", task.name, if ok { "pass" } else { "FAIL" }, took.as_secs_f32());
                if !ok || std::env::var_os("LIVE_LOG").is_some() {
                    println!("{}", log.lines().map(|l| format!("    | {l}\n")).collect::<String>());
                }
            }
        }
        println!("== {model}: {passed} of {total} passed");
    }
}
