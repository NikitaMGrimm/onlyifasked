use std::fs;
use std::time::Duration;

use onlyifasked::outbox::deliver;
use onlyifasked::ports::PortError;
use onlyifasked::test_support::FakeChat;
use serde_json::{Value, json};

#[tokio::test(start_paused = true)]
async fn each_file_is_posted_at_most_once_and_records_its_result() {
    let dir = tempfile::tempdir().unwrap();
    let outbox = dir.path().join("outbox");
    fs::create_dir(&outbox).unwrap();
    let chat = FakeChat::default();
    chat.messages.lock().unwrap().push(
        serde_json::from_value(json!({
            "id":"5","guild_id":"1","channel_id":"2","author_id":"3",
            "timestamp":"2026-01-01T00:00:00Z","content":"The export fails."
        }))
        .unwrap(),
    );
    let write = |name: &str, value: Value| fs::write(outbox.join(name), value.to_string()).unwrap();
    let reply = json!({"channel":"2","message":"5","text":"Fixed in 1.2."});
    write("a.json", reply.clone());
    write(
        "b.json",
        json!({"channel":"2","message":"6","text":"Gone."}),
    );
    write("c.json", json!({"text":"Where?"}));
    write("d.tmp", reply.clone());
    for _ in 0..2 {
        deliver(dir.path(), &chat, Duration::from_secs(4))
            .await
            .unwrap();
    }
    *chat.send_error.lock().unwrap() = Some(PortError::Timeout);
    write("e.json", reply);
    deliver(dir.path(), &chat, Duration::ZERO).await.unwrap();

    let sent = chat.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].message_id, "5");
    assert!(sent[0].nonce.len() <= 25);
    let result = |name: &str| -> Value {
        serde_json::from_slice(&fs::read(outbox.join("done").join(name)).unwrap()).unwrap()
    };
    assert_eq!(result("a.json")["sent"], sent[0].id.as_str());
    assert_eq!(result("a.json")["text"], "Fixed in 1.2.");
    for name in ["b.json", "c.json", "e.json"] {
        assert!(result(name)["failed"].is_string(), "{name}");
    }
    let left: Vec<_> = fs::read_dir(&outbox)
        .unwrap()
        .map(|f| f.unwrap().file_name())
        .collect();
    assert_eq!(left.len(), 2, "{left:?}");
}
