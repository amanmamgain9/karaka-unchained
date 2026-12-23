//! dsh v4's image blocks: their JSON, and what a model reads for them.

use karaka_attachment::{ImageMediaType, ImageRef};
use karaka_model::{Block, IMAGE_UNAVAILABLE, Message, Role};
use karaka_session::{ContentBlock, Entry, SessionEvent, SessionLog, UserMessage, UserSource};
use serde_json::{Value, json};

const OFFLOADED: &str =
    "[image omitted to fit request image limits; ask the user to attach it again if needed]";

fn reference(id: &str) -> ImageRef {
    ImageRef::new(id, ImageMediaType::Jpeg, 3, 640, 480)
}

fn image_json(id: &str) -> Value {
    json!({ "type": "image", "attachment": { "attachmentId": id, "mediaType": "image/jpeg",
                                             "bytes": 3, "width": 640, "height": 480 } })
}

fn with(mut json: Value, key: &str, value: Value) -> Value {
    json[key] = value;
    json
}

fn image(id: &str) -> Block {
    Block::image(reference(id))
}

fn text(text: &str) -> Block {
    Block::Text(text.into())
}

/// Image blocks that can't be read as one.
fn malformed() -> [Value; 6] {
    let attachment = |key: &str, value: Value| {
        let mut json = image_json("a");
        json["attachment"][key] = value;
        json
    };
    [
        json!({ "type": "image" }),
        json!({ "type": "image", "attachment": { "attachmentId": "a" } }),
        attachment("attachmentId", json!("")),
        attachment("width", json!(0)),
        attachment("name", json!(null)),
        with(image_json("a"), "offloaded", json!(false)),
    ]
}

fn user_event(seq: u64, content: Value) -> Value {
    json!({ "type": "user/message", "seq": seq, "time": 1, "data": {
                "id": format!("u{seq}"), "role": "user", "content": content,
                "source": { "kind": "user" } },
            "surfaceOp": "append" })
}

fn log(rows: &[Value]) -> SessionLog {
    let mut log = SessionLog::new();
    for row in rows {
        log.push(serde_json::from_value(row.clone()).unwrap())
            .unwrap();
    }
    log
}

fn blocks(content: Value) -> Vec<Block> {
    let mut messages = log(&[user_event(0, content)]).messages();
    assert_eq!(messages.len(), 1);
    messages.remove(0).content
}

#[test]
fn an_image_block_reads_and_writes_back_the_same_json() {
    let mut full = image_json("a");
    full["attachment"]["name"] = json!("wall.jpg");
    full["attachment"]["originalDimensions"] = json!({ "width": 6400, "height": 4800 });
    full["attachment"]["later"] = json!({ "b": 1, "a": null });
    full["offloaded"] = json!(true);
    full["note"] = json!("x");
    for json in [image_json("a"), full] {
        let block: ContentBlock = serde_json::from_value(json.clone()).unwrap();
        assert!(matches!(block, ContentBlock::Image(_)), "{json}");
        assert_eq!(block.type_name(), Some("image"));
        assert_eq!(serde_json::to_string(&block).unwrap(), json.to_string());
    }
    assert_eq!(
        serde_json::to_value(ContentBlock::image(reference("a"))).unwrap(),
        image_json("a")
    );
}

#[test]
fn a_malformed_image_block_is_kept_as_it_was() {
    for json in malformed() {
        let block: ContentBlock = serde_json::from_value(json.clone()).unwrap();
        assert!(matches!(block, ContentBlock::Other(_)), "{json}");
        assert_eq!(block.type_name(), Some("image"));
        assert_eq!(serde_json::to_string(&block).unwrap(), json.to_string());
    }
}

#[test]
fn an_event_with_images_reads_and_writes_back_the_same_json() {
    let mut content = vec![json!({ "type": "text", "text": "look" }), image_json("a")];
    content.extend(malformed());
    let row = user_event(0, Value::Array(content));
    let entry: Entry = serde_json::from_value(row.clone()).unwrap();
    assert_eq!(serde_json::to_string(&entry).unwrap(), row.to_string());
}

#[test]
fn a_users_images_are_in_the_history_without_their_bytes() {
    let mut message = UserMessage::text("u", UserSource::user(), "what is this?");
    message
        .content
        .insert(0, ContentBlock::image(reference("a")));
    message.content.push(ContentBlock::image(reference("b")));
    let mut log = SessionLog::new();
    log.append(SessionEvent::user(message)).unwrap();
    assert_eq!(
        log.messages(),
        [Message {
            role: Role::User,
            content: vec![image("a"), text("what is this?"), image("b")],
        }]
    );
}

#[test]
fn a_malformed_image_reads_as_no_longer_available() {
    for json in malformed() {
        assert_eq!(
            blocks(json!([{ "type": "text", "text": "look" }, json])),
            [text("look"), text(IMAGE_UNAVAILABLE)],
        );
    }
}

#[test]
fn an_offloaded_image_reads_as_omitted() {
    let offloaded = with(image_json("a"), "offloaded", json!(true));
    assert_eq!(
        blocks(json!([offloaded, image_json("b")])),
        [text(OFFLOADED), image("b")]
    );
}

/// dsh's projection.spec.ts: "preserves message identity, original data, and
/// previously derived snapshots" (`:33`).
#[test]
fn an_offload_event_takes_out_the_images_it_marks() {
    let content = json!([
        image_json("a"),
        { "type": "text", "text": "and" },
        { "type": "image" },
        image_json("b"),
        image_json("c"),
    ]);
    let offload = |seq: u64, indexes: Value| {
        json!({ "type": "image/offload", "seq": seq, "time": 1,
                "data": { "targets": [{ "seq": 0, "imageIndexes": indexes }] } })
    };
    let rows = [
        user_event(0, content),
        user_event(1, json!([image_json("a")])),
        offload(2, json!([0])),
        // Indexes count every image block, the one that can't be read too.
        offload(3, json!([2])),
    ];
    let log = log(&rows);
    assert_eq!(
        log.messages()[0].content,
        [
            text(OFFLOADED),
            text("and"),
            text(IMAGE_UNAVAILABLE),
            text(OFFLOADED),
            image("c"),
        ]
    );
    // The same photo in another message stays.
    assert_eq!(log.messages()[1].content, [image("a")]);
    // The log keeps what was sent.
    assert_eq!(serde_json::to_value(&log.events()[0]).unwrap(), rows[0]);
}

/// Kept in the history, for a provider to refuse as dsh's do.
#[test]
fn a_stored_assistant_image_isnt_dropped() {
    let row = json!({ "type": "assistant/message", "seq": 0, "time": 1, "data": {
            "turn": 1, "step": 1, "stream": [],
            "message": { "id": "a", "role": "assistant",
                "content": [{ "type": "text", "text": "here" }, image_json("a")],
                "source": { "kind": "model", "provider": "p", "model": "m" } } },
        "surfaceOp": "append" });
    assert_eq!(
        log(&[row]).messages()[0].content,
        [text("here"), image("a")]
    );
}

/// One change to the agent's next-turn queue.
fn splice(seq: u64, removed: u64, inserted: &[(&str, &str)], outcome: Option<&str>) -> Value {
    let inserted: Vec<Value> = inserted
        .iter()
        .map(|(id, photo)| {
            json!({ "id": id, "role": "user", "content": [image_json(photo)],
                    "source": { "kind": "user" } })
        })
        .collect();
    let mut data = json!({ "target": "next-turn", "start": 0, "inserted": inserted });
    if removed > 0 {
        data["removedCount"] = json!(removed);
    }
    if let Some(outcome) = outcome {
        data["outcome"] = json!(outcome);
    }
    json!({ "type": "agent/inbox/spliced", "seq": seq, "time": 1, "data": data })
}

fn photos(rows: &[Value]) -> Vec<String> {
    log(rows)
        .images()
        .into_iter()
        .map(|image| image.attachment_id)
        .collect()
}

#[test]
fn a_chats_images_are_those_its_next_request_carries() {
    let offloaded = with(image_json("b"), "offloaded", json!(true));
    let mut rows = vec![
        user_event(0, json!([image_json("a"), offloaded])),
        // The same photo again is sent again.
        user_event(1, json!([image_json("a"), image_json("c")])),
    ];
    assert_eq!(photos(&rows), ["a", "a", "c"]);
    // A compaction's summary takes the place of the first message.
    let mut summary = user_event(2, json!([{ "type": "text", "text": "summary" }]));
    summary["surfaceOp"] = json!({ "op": "replace", "startSeq": 0, "endSeq": 0 });
    summary["sourceEventSeqs"] = json!([0]);
    rows.push(summary);
    assert_eq!(photos(&rows), ["a", "c"]);
}

/// Each photo counts once on its way from the queue to the history.
#[test]
fn a_waiting_messages_images_count_until_it_is_dropped() {
    let turn = |kind: &str, seq: u64| {
        let mut data = json!({ "turn": 1 });
        if kind == "turn/end" {
            data["reason"] = json!({ "kind": "completed" });
        }
        json!({ "type": kind, "seq": seq, "time": 1, "data": data })
    };
    let queued = splice(0, 0, &[("u3", "a"), ("later", "b")], None);
    let started = turn("turn/start", 1);
    let taken = splice(2, 1, &[], None);
    assert_eq!(photos(std::slice::from_ref(&queued)), ["a", "b"]);
    // The step took the first, and hasn't logged it.
    let mut rows = vec![queued.clone(), started.clone(), taken];
    assert_eq!(photos(&rows), ["a", "b"]);
    // Logged, by its id.
    let mut logged = rows.clone();
    logged.push(user_event(3, json!([image_json("a")])));
    assert_eq!(photos(&logged), ["a", "b"]);
    // Or the turn ended without it.
    rows.push(turn("turn/end", 3));
    assert_eq!(photos(&rows), ["b"]);
    // A cancel drops what is queued.
    assert!(photos(&[queued, started, splice(2, 2, &[], Some("canceled"))]).is_empty());
}
