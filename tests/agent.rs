mod common;

use std::fs;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use common::*;
use llm_code::agent::{Agent, Approval, End, Options, Ui};
use llm_code::config::{Settings, Think};
use llm_code::http::Address;
use llm_code::ollama::{Client, Error};
use llm_code::tools::Pending;
use serde_json::{Value, json};

static NEVER: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Script2 {
    answers: Vec<Approval>,
    go_on: bool,
    asked: usize,
    questions: usize,
    shown: String,
    notices: String,
}

impl Ui for Script2 {
    fn waiting(&mut self) {}
    fn thinking(&mut self) {}
    fn text(&mut self, t: &str) {
        self.shown.push_str(t);
    }
    fn end_text(&mut self) {}
    fn tool(&mut self, _: &str) {}
    fn notice(&mut self, t: &str) {
        self.notices.push_str(t);
    }
    fn preview(&mut self, _: &Pending) {}
    fn approve(&mut self, _: &Pending) -> Approval {
        self.asked += 1;
        self.answers.remove(0)
    }
    fn ask_continue(&mut self, _: &str) -> bool {
        self.questions += 1;
        self.go_on
    }
}

struct World {
    dir: tempfile::TempDir,
    fake: Fake,
    ui: Script2,
}

impl World {
    fn new(script: Vec<Script>, answers: &[Approval]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("p")).unwrap();
        fs::write(dir.path().join("p/a.txt"), "one\ntwo\n").unwrap();
        Self { dir, fake: serve(script), ui: Script2 { answers: answers.to_vec(), ..Default::default() } }
    }
    fn agent(&mut self) -> Agent {
        let options = Options {
            model: "tiny:1b".into(),
            settings: Settings::default(),
            command_timeout: Duration::from_secs(5),
            project: self.dir.path().join("p").canonicalize().unwrap(),
            home: self.dir.path().into(),
            sessions: self.dir.path().join("s"),
            extra_prompt: String::new(),
            step_limit: 25,
        };
        Agent::new(Client::new(Address::parse(&self.fake.url).unwrap(), &NEVER), options, &NEVER, &mut self.ui)
    }
    fn file(&self) -> String {
        fs::read_to_string(self.dir.path().join("p/a.txt")).unwrap()
    }
    /// The last message the model was sent in request `n`.
    fn sent(&self, n: usize) -> Value {
        self.fake.chats.lock().unwrap()[n]["messages"].as_array().unwrap().last().unwrap().clone()
    }
}

fn read() -> Script {
    call("read_file", json!({"path": "a.txt"}))
}
fn edit(old: &str, new: &str) -> Script {
    call("edit_file", json!({"path": "a.txt", "old_text": old, "new_text": new}))
}

#[test]
fn reads_edits_and_answers() {
    let mut w = World::new(vec![read(), edit("two", "2"), text("Done.")], &[Approval::Yes]);
    let mut a = w.agent();
    assert_eq!(a.turn("change it", &mut w.ui).unwrap(), End::Finished);
    assert_eq!((w.file().as_str(), w.ui.shown.as_str()), ("one\n2\n", "Done."));
    assert_eq!(w.sent(1), json!({"role": "tool", "tool_name": "read_file", "content": "1\tone\n2\ttwo\n"}));
    assert_eq!(a.usage().1, 4096); // the smaller size Ollama reported
}

#[test]
fn declining_changes_nothing_and_tells_the_model() {
    let mut w = World::new(vec![edit("two", "2"), text("ok")], &[Approval::No]);
    w.agent().turn("x", &mut w.ui).unwrap();
    assert_eq!(w.file(), "one\ntwo\n");
    assert!(w.sent(1)["content"].as_str().unwrap().contains("declined"));
}

#[test]
fn stopping_skips_the_remaining_calls() {
    let e = json!({"path": "a.txt", "old_text": "two", "new_text": "2"});
    let mut w = World::new(vec![calls(&[("edit_file", e.clone()), ("edit_file", e)]), text("ok")], &[Approval::Stop]);
    let mut a = w.agent();
    assert_eq!(a.turn("x", &mut w.ui).unwrap(), End::Stopped);
    assert_eq!((w.file().as_str(), w.ui.asked), ("one\ntwo\n", 1));
    a.turn("again", &mut w.ui).unwrap();
    assert_eq!(w.fake.chats.lock().unwrap()[1]["messages"].as_array().unwrap().len(), 6);
}

#[test]
fn always_covers_edits_but_only_the_same_command() {
    let run = |c: &str| call("run_command", json!({"command": c}));
    let script = vec![edit("one", "1"), edit("two", "2"), run("echo a"), run("echo a"), run("echo b"), text("ok")];
    let mut w = World::new(script, &[Approval::Always, Approval::Always, Approval::Yes]);
    w.agent().turn("x", &mut w.ui).unwrap();
    assert_eq!((w.file().as_str(), w.ui.asked), ("1\n2\n", 3));
}

#[test]
fn repeated_calls_are_stopped() {
    let mut w = World::new(vec![read(), read(), read(), read()], &[]);
    assert_eq!(w.agent().turn("x", &mut w.ui).unwrap(), End::Stopped);
    assert_eq!((w.ui.questions, w.fake.chats.lock().unwrap().len()), (1, 3));
}

#[test]
fn long_runs_ask_before_going_on() {
    let script = (1..60).map(|i| call("search", json!({"query": format!("q{i}")}))).collect();
    let mut w = World::new(script, &[]);
    assert_eq!(w.agent().turn("x", &mut w.ui).unwrap(), End::Stopped);
    assert_eq!((w.ui.questions, w.fake.chats.lock().unwrap().len()), (1, 25));
}

#[test]
fn bad_calls_are_explained_or_retried() {
    let script = vec![
        Script::Status(500, json!({"error": "error parsing tool call: raw='{'"})),
        call("read_file", json!({})),
        text(r#"{"name": "read_file", "arguments": {"path": "a.txt"}}"#),
        text("ok"),
    ];
    let mut w = World::new(script, &[]);
    assert_eq!(w.agent().turn("x", &mut w.ui).unwrap(), End::Finished);
    assert!(w.sent(2)["content"].as_str().unwrap().contains("read_file needs path"));
    assert_eq!(w.sent(3)["content"], "1\tone\n2\ttwo\n");
}

#[test]
fn a_lost_connection_keeps_the_conversation() {
    let mut w = World::new(vec![Script::Drop("half"), text("ok")], &[]);
    let mut a = w.agent();
    assert!(matches!(a.turn("first", &mut w.ui), Err(Error::Lost(_))));
    drop(a);
    let mut a = w.agent();
    assert_eq!(a.resume().unwrap(), 2);
    a.turn("continue", &mut w.ui).unwrap();
    let chats = w.fake.chats.lock().unwrap();
    let sent: Vec<_> = chats[1]["messages"].as_array().unwrap()[1..].iter().map(|m| m["content"].clone()).collect();
    assert_eq!(sent, ["first", "half", "continue"]);
}

#[test]
fn long_conversations_stay_within_the_limit() {
    let big = "word ".repeat(1400);
    let mut w = World::new((0..15).map(|_| text("ok")).collect(), &[]);
    fs::write(w.dir.path().join("p/a.txt"), &big).unwrap();
    w.ui.go_on = true;
    let mut a = w.agent();
    for _ in 0..15 {
        let _ = a.turn(&big[..2000], &mut w.ui);
        let (used, limit) = a.usage();
        assert!(used < limit, "{used} of {limit}");
    }
    assert!(w.ui.notices.contains("no longer fits"));
}

#[test]
fn results_are_not_discarded_before_the_model_sees_them() {
    let many: Vec<_> = (1..=10).map(|i| ("read_file", json!({"path": "a.txt", "start_line": i}))).collect();
    let mut w = World::new(vec![text("hi"), calls(&many), text("ok")], &[]);
    fs::write(w.dir.path().join("p/a.txt"), format!("{}\n", "word ".repeat(150)).repeat(20)).unwrap();
    let mut a = w.agent();
    a.turn("first", &mut w.ui).unwrap();
    a.turn("x", &mut w.ui).unwrap();
    let chats = w.fake.chats.lock().unwrap();
    let messages = chats[2]["messages"].as_array().unwrap();
    let results: Vec<_> =
        messages.iter().filter(|m| m["role"] == "tool").map(|m| m["content"].as_str().unwrap()).collect();
    assert_eq!(results.len(), 10);
    assert!(results[0].contains("word") && results[9].contains("Not done yet"), "{results:?}");
    assert!(!results.iter().any(|r| r.contains("removed to save space")));
}

#[test]
fn old_tool_output_is_cleared_quietly_and_the_conversation_kept() {
    let review = format!("My observations: 1. alpha 2. beta. {}", "detail ".repeat(400));
    let part = |n: usize| call("read_file", json!({"path": "a.txt", "start_line": n}));
    let script = vec![part(1), text(&review), part(5), text("two"), part(9), text("three"), part(13), text("four")];
    let mut w = World::new(script, &[]);
    fs::write(w.dir.path().join("p/a.txt"), format!("{}\n", "word ".repeat(150)).repeat(20)).unwrap();
    let mut a = w.agent();
    for request in ["review it", "b", "c", "do 2 from the observations"] {
        a.turn(request, &mut w.ui).unwrap();
    }
    let chats = w.fake.chats.lock().unwrap();
    let last = chats.last().unwrap()["messages"].to_string();
    assert!(last.contains("removed to save space"), "nothing was trimmed");
    assert!(last.contains("My observations"), "the conversation was lost");
    assert!(!w.ui.notices.contains("memory"), "{}", w.ui.notices);
}

#[test]
fn a_file_read_again_is_kept_once() {
    let mut w = World::new(vec![read(), text("a"), read(), text("b"), text("c")], &[]);
    fs::write(w.dir.path().join("p/a.txt"), format!("{}\n", "word ".repeat(20)).repeat(25)).unwrap();
    let mut a = w.agent();
    for request in ["one", "two", "three"] {
        a.turn(request, &mut w.ui).unwrap();
    }
    let chats = w.fake.chats.lock().unwrap();
    let copies = |i: usize| chats[i]["messages"].to_string().matches(r#""content":"1\tword"#).count();
    assert_eq!((copies(3), copies(4)), (2, 1)); // cleared between requests, not during one
}

#[test]
fn trimming_makes_room_and_is_mentioned_once() {
    let script = (1..=12).map(|i| call("read_file", json!({"path": "a.txt", "start_line": i}))).chain([text("ok")]);
    let mut w = World::new(script.collect(), &[]);
    fs::write(w.dir.path().join("p/a.txt"), format!("{}\n", "word ".repeat(150)).repeat(20)).unwrap();
    w.agent().turn("x", &mut w.ui).unwrap();
    assert_eq!(w.ui.notices.matches("the model's memory").count(), 1, "{}", w.ui.notices);
    assert_eq!(w.ui.notices.matches("ollama stop tiny:1b").count(), 1, "{}", w.ui.notices);
    // Trimming rewrites what was already sent, so most steps must not do it.
    let chats = w.fake.chats.lock().unwrap();
    let list = |i: usize| chats[i]["messages"].as_array().unwrap().clone();
    let rewrites = (1..chats.len()).filter(|&i| !list(i).starts_with(&list(i - 1))).count();
    assert!((1..=5).contains(&rewrites), "{rewrites}");
}

#[test]
fn project_instructions_and_prompt_size() {
    let mut w = World::new(vec![text("a"), text("b")], &[]);
    w.agent().turn("x", &mut w.ui).unwrap();
    let size = {
        let chats = w.fake.chats.lock().unwrap();
        chats[0]["messages"][0]["content"].as_str().unwrap().len() + chats[0]["tools"].to_string().len()
    };
    assert!(size < 4_000, "{size}");
    assert!(w.fake.chats.lock().unwrap()[0]["messages"][0]["content"].as_str().unwrap().contains("\na.txt"));
    // Small models garble long absolute paths, so they are never given one.
    let first = w.fake.chats.lock().unwrap()[0].to_string();
    assert!(!first.contains(w.dir.path().file_name().unwrap().to_str().unwrap()));
    fs::write(w.dir.path().join("p/CLAUDE.md"), format!("claude rules {}", "x".repeat(9000))).unwrap();
    fs::write(w.dir.path().join("p/AGENTS.md"), "agent rules").unwrap();
    w.agent().turn("x", &mut w.ui).unwrap();
    let chats = w.fake.chats.lock().unwrap();
    let system = chats[1]["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("claude rules") && !system.contains("agent rules") && system.len() < 5_500);
    assert!(w.ui.notices.contains("CLAUDE.md is long"));
}

#[test]
fn undo_reverses_the_last_request_and_tells_the_model() {
    let new = |text: &str| call("write_file", json!({"path": "new.txt", "content": text}));
    let script = vec![edit("one", "1"), text("a"), edit("two", "2"), new("x"), text("b"), text("c")];
    let mut w = World::new(script, &[Approval::Yes; 3]);
    let mut a = w.agent();
    a.turn("first", &mut w.ui).unwrap();
    a.turn("second", &mut w.ui).unwrap();
    assert_eq!(w.file(), "1\n2\n");
    let created = w.dir.path().join("p/new.txt");
    assert!(created.exists());
    assert_eq!(a.undo().unwrap(), ["Restored a.txt", "Deleted new.txt, which that request had created"]);
    assert_eq!((w.file().as_str(), created.exists()), ("1\ntwo\n", false));
    a.turn("third", &mut w.ui).unwrap();
    let sent = w.sent(5)["content"].as_str().unwrap().to_string();
    assert!(sent.contains("undid") && sent.contains("a.txt, new.txt") && sent.ends_with("third"), "{sent}");
    a.undo().unwrap();
    assert_eq!(w.file(), "one\ntwo\n");
    assert!(a.undo().unwrap_err().contains("Nothing to undo"));
}

#[test]
fn undo_keeps_changes_made_by_others() {
    let new = call("write_file", json!({"path": "new.txt", "content": "x"}));
    let mut w = World::new(vec![edit("one", "1"), new, text("a")], &[Approval::Yes; 2]);
    let mut a = w.agent();
    a.turn("x", &mut w.ui).unwrap();
    fs::write(w.dir.path().join("p/a.txt"), "1\ntwo\nmine\n").unwrap();
    assert!(a.undo().unwrap_err().contains("a.txt has changed since"));
    assert_eq!(w.file(), "1\ntwo\nmine\n");
    assert!(w.dir.path().join("p/new.txt").exists(), "all or nothing");
    fs::write(w.dir.path().join("p/a.txt"), "1\ntwo\n").unwrap();
    a.undo().unwrap(); // still possible once the file is back
    assert_eq!(w.file(), "one\ntwo\n");
}

#[test]
fn mentioned_files_are_read_up_front() {
    let mut w = World::new(vec![text("ok"), text("ok")], &[]);
    fs::write(w.dir.path().join("p/my notes.md"), "note\n").unwrap();
    fs::write(w.dir.path().join("secret"), "no").unwrap();
    let mut a = w.agent();
    a.turn("explain @a.txt, and @\"my notes.md\" @a.txt for me@example.com with @dataclass", &mut w.ui).unwrap();
    let sent = w.fake.chats.lock().unwrap()[0]["messages"].as_array().unwrap().clone();
    let roles: Vec<_> = sent.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["system", "user", "assistant", "tool", "tool"]);
    assert_eq!((&sent[3]["content"], &sent[4]["content"]), (&json!("1\tone\n2\ttwo\n"), &json!("1\tnote\n")));
    assert!(!w.ui.notices.contains("not included"), "{}", w.ui.notices); // @dataclass is no path
    a.turn("see @nope.rs and @../secret", &mut w.ui).unwrap();
    assert!(w.ui.notices.contains("@nope.rs") && w.ui.notices.contains("@../secret"), "{}", w.ui.notices);
    assert_eq!(w.sent(1)["role"], "user");
}

#[test]
fn too_many_mentions_leave_room() {
    let mut w = World::new(vec![text("ok")], &[]);
    let names: Vec<_> = (0..8).map(|i| format!("f{i}.txt")).collect();
    for n in &names {
        fs::write(w.dir.path().join("p").join(n), "some words here\n".repeat(400)).unwrap();
    }
    let request = names.iter().map(|n| format!("@{n} ")).collect::<String>();
    assert_eq!(w.agent().turn(&request, &mut w.ui).unwrap(), End::Finished);
    assert!(w.ui.notices.contains("too much at once") && w.ui.notices.contains("@f7.txt"), "{}", w.ui.notices);
    assert!(!w.ui.notices.contains("forgetting"), "{}", w.ui.notices);
}

#[test]
fn the_users_own_commands_are_shared_with_the_model() {
    let mut w = World::new(vec![text("ok")], &[]);
    let mut a = w.agent();
    let shown = a.shell("echo hello; exit 3", false, &mut w.ui).unwrap();
    assert!(shown.contains("hello") && shown.contains("exit code 3"), "{shown}");
    a.turn("why?", &mut w.ui).unwrap();
    assert_eq!(w.ui.asked, 0); // typed by the user, so no approval
    let sent = w.fake.chats.lock().unwrap()[0]["messages"].to_string();
    assert!(sent.contains("echo hello; exit 3") && sent.contains("Command failed (exit code 3)."), "{sent}");
}

#[test]
fn the_model_responds_to_a_command_of_the_user() {
    // It may look at a file first, but stops after the explanation.
    let tools = json!([{"function": {"name": "run_command", "arguments": {"command": "echo again"}}}]);
    let both = Script::Stream(vec![
        json!({"message": {"role": "assistant", "content": "It printed hello.", "tool_calls": tools}, "done": false}),
        done(),
    ]);
    let read = call("read_file", json!({"path": "a.txt"}));
    let mut w = World::new(vec![read, both, text("ok")], &[]);
    let mut a = w.agent();
    a.shell("echo hello", true, &mut w.ui).unwrap();
    assert_eq!(a.respond(&mut w.ui).unwrap(), End::Finished);
    assert_eq!((w.ui.shown.as_str(), w.ui.asked), ("It printed hello.", 0));
    a.turn("thanks", &mut w.ui).unwrap();
    let sent = w.fake.chats.lock().unwrap()[2]["messages"].to_string();
    assert!(sent.contains("It printed hello.") && sent.matches("echo hello").count() == 1, "{sent}");
}

fn long_chat(ending: Vec<Script>) -> (World, Agent) {
    let answer: &'static str = Box::leak("Long answer. ".repeat(300).into_boxed_str());
    let mut script = vec![edit("two", "2"), text(answer), text("Latest answer.")];
    script.extend(ending);
    let mut w = World::new(script, &[Approval::Yes, Approval::Yes]);
    let mut a = w.agent();
    a.turn("first request", &mut w.ui).unwrap();
    a.turn("second request", &mut w.ui).unwrap();
    (w, a)
}

#[test]
fn compact_shortens_the_conversation_and_survives_a_restart() {
    let (mut w, mut a) = long_chat(vec![text("- THE SUMMARY"), text("ok"), text("ok")]);
    let (before, after) = a.compact("the edit", &mut w.ui).unwrap().unwrap();
    assert!(after < before / 2 && a.usage().0 == after, "{before} {after}");
    let asked = w.fake.chats.lock().unwrap()[3].clone();
    assert_eq!(asked["tools"], json!([]));
    assert!(asked["messages"][1]["content"].as_str().unwrap().contains("the edit"));

    a.turn("third request", &mut w.ui).unwrap();
    let sent = w.fake.chats.lock().unwrap()[4]["messages"].clone();
    let all = sent.to_string();
    for part in ["THE SUMMARY", "first request", "a.txt", "second request", "Latest answer.", "third request"] {
        assert!(all.contains(part), "{part} not in {all}");
    }
    assert!(!all.contains("Long answer."));
    a.undo().unwrap(); // still possible
    assert_eq!(w.file(), "one\ntwo\n");

    let mut b = w.agent();
    assert_eq!(b.resume().unwrap(), 6);
    b.turn("fourth request", &mut w.ui).unwrap();
    let resumed = w.fake.chats.lock().unwrap()[5]["messages"].clone();
    assert_eq!(resumed[1], sent[1]);
}

#[test]
fn a_failed_compact_changes_nothing() {
    let (mut w, mut a) = long_chat(vec![text(" "), Script::Drop("- part"), text("ok")]);
    let before = a.usage();
    assert!(a.compact("", &mut w.ui).is_err());
    assert!(a.compact("", &mut w.ui).is_err());
    assert_eq!(a.usage(), before);
    a.turn("next", &mut w.ui).unwrap();
    assert!(w.fake.chats.lock().unwrap()[5]["messages"].to_string().contains("Long answer."));
}

#[test]
fn a_short_conversation_is_not_compacted() {
    let mut w = World::new(vec![text("hi")], &[]);
    let mut a = w.agent();
    assert_eq!(a.compact("", &mut w.ui).unwrap(), None);
    a.turn("hello", &mut w.ui).unwrap();
    assert_eq!(a.compact("", &mut w.ui).unwrap(), None);
    assert_eq!(w.fake.chats.lock().unwrap().len(), 1);
}

#[test]
fn a_model_that_cannot_think_still_works() {
    let error = json!({"error": "\"tiny:1b\" does not support thinking"});
    let mut w = World::new(vec![Script::Status(400, error), text("ok")], &[]);
    let mut a = w.agent();
    a.set_think(Some(Think::Switch(true)));
    assert_eq!(a.turn("x", &mut w.ui).unwrap(), End::Finished);
    assert!(w.ui.notices.contains("cannot think"));
    let chats = w.fake.chats.lock().unwrap();
    assert_eq!((&chats[0]["think"], chats[1].get("think")), (&json!(true), None));
}

#[test]
fn init_writes_instructions_only_if_approved() {
    let answer = || text("```markdown\n# Shop\nRun `make`.\n```");
    let mut w = World::new(vec![answer(), answer(), text(" ")], &[Approval::No, Approval::Yes]);
    let file = w.dir.path().join("p/CLAUDE.md");
    let mut a = w.agent();
    let before = a.usage().0;
    assert!(!a.init(&mut w.ui).unwrap() && !file.exists());
    assert!(a.init(&mut w.ui).unwrap());
    assert_eq!(fs::read_to_string(&file).unwrap(), "# Shop\nRun `make`.\n");
    assert_eq!(a.usage().0, before); // takes nothing from the conversation
    assert!(w.fake.chats.lock().unwrap()[0]["messages"][1]["content"].as_str().unwrap().contains("a.txt"));
    a.undo().unwrap();
    assert!(!file.exists() && a.init(&mut w.ui).is_err());
}
