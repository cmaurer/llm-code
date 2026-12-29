mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::*;
use llm_code::config::Settings;
use llm_code::http::Address;
use llm_code::message::Message;
use llm_code::ollama::{ChatRequest, Client, Error, Piece, Reply};
use serde_json::json;

static NEVER: AtomicBool = AtomicBool::new(false);

fn chat(url: &str, stop: &'static AtomicBool) -> (Result<Reply, (Error, String)>, String) {
    let client = Client::new(Address::parse(url).unwrap(), stop);
    let mut shown = String::new();
    let request = ChatRequest {
        model: "tiny:1b",
        messages: &[Message::user("hi")],
        tools: &json!([]),
        settings: &Settings { context: 4096, ..Default::default() },
        max_reply: 100,
    };
    let reply = client.chat(&request, &mut |p| {
        if let Piece::Text(t) = p {
            shown.push_str(t)
        }
    });
    (reply, shown)
}

#[test]
fn streams_text_and_tool_calls() {
    let fake = serve(vec![text("héllo ✓"), call("read_file", json!({"path": "a"}))]);
    let (reply, shown) = chat(&fake.url, &NEVER);
    let reply = reply.unwrap();
    assert_eq!((reply.content.as_str(), shown.as_str(), reply.prompt_tokens), ("héllo ✓", "héllo ✓", 500));
    let reply = chat(&fake.url, &NEVER).0.unwrap();
    assert_eq!(reply.tool_calls[0].function.arguments, json!({"path": "a"}));
    assert_eq!(fake.chats.lock().unwrap()[0]["options"]["num_ctx"], 4096);
}

#[test]
fn errors_are_told_apart() {
    let fake = serve(vec![Script::Status(500, json!({"error": "out of memory"})), Script::Drop("par")]);
    assert_eq!(chat(&fake.url, &NEVER).0.unwrap_err().0, Error::Api("out of memory".into()));
    let (e, partial) = chat(&fake.url, &NEVER).0.unwrap_err();
    assert!(matches!(e, Error::Lost(_)), "{e:?}");
    assert_eq!(partial, "par");
    let (e, _) = chat("http://127.0.0.1:1", &NEVER).0.unwrap_err();
    assert!(matches!(e, Error::NotRunning(_)), "{e:?}");
}

#[test]
fn interrupt_ends_a_silent_wait_and_hangs_up() {
    static STOP: AtomicBool = AtomicBool::new(false);
    let fake = serve(vec![Script::Hang]);
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(300));
        STOP.store(true, Ordering::Relaxed);
    });
    let start = Instant::now();
    assert_eq!(chat(&fake.url, &STOP).0.unwrap_err().0, Error::Interrupted);
    assert!(start.elapsed() < Duration::from_secs(1));
    std::thread::sleep(Duration::from_millis(200));
    assert!(*fake.hung_up.lock().unwrap());
}

#[test]
fn model_details() {
    let fake = serve(vec![]);
    let client = Client::new(Address::parse(&fake.url).unwrap(), &NEVER);
    assert_eq!(client.models().unwrap(), ["tiny:1b", "notools:1b"]);
    assert!(client.show("tiny:1b").unwrap().tools);
    assert!(client.show("far").unwrap().cloud);
    assert!(matches!(client.show("gone"), Err(Error::Api(_))));
    assert_eq!(client.context_length("tiny:1b").unwrap(), Some(4096));
    assert_eq!(client.context_length("other").unwrap(), None);
}
