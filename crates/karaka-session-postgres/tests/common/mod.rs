//! What every test here shares: the database and the session fixtures.

#![allow(dead_code)]

pub mod db;

use std::sync::{Arc, Mutex};

use karaka_session::{Entry, SessionHeader, SessionId};
use karaka_session_postgres::{ConnectOptions, Log, PostgresSessionPersistence};
use serde_json::{Value, json};

pub fn id(name: &str) -> SessionId {
    SessionId::new(name)
}

/// A header for `name`, created at 1000, in `cwd`. (contract.ts: `meta`.)
pub fn meta(name: &str, cwd: Option<&str>) -> SessionHeader {
    let mut header = SessionHeader::new(id(name), 1000);
    header.cwd = cwd.map(str::to_owned);
    header
}

pub fn entries(rows: Value) -> Vec<Entry> {
    serde_json::from_value(rows).expect("the rows read as events")
}

/// A well-formed one-turn log, seqs 0 to 5. (contract.ts: `oneTurnLog`.)
pub fn one_turn_log() -> Vec<Entry> {
    entries(json!([
        { "type": "turn/start", "seq": 0, "time": 1, "data": { "turn": 1 } },
        { "type": "user/message", "seq": 1, "time": 2, "surfaceOp": "append", "data": {
            "id": "one-turn-user", "role": "user",
            "content": [{ "type": "text", "text": "hi" }], "source": { "kind": "user" }
        } },
        { "type": "step/start", "seq": 2, "time": 3, "data": { "turn": 1, "step": 1 } },
        { "type": "assistant/message", "seq": 3, "time": 4, "surfaceOp": "append", "data": {
            "turn": 1, "step": 1,
            "message": {
                "id": "one-turn-assistant", "role": "assistant",
                "content": [{ "type": "text", "text": "hello" }],
                "source": { "kind": "model", "provider": "mock", "model": "mock" }
            },
            "stream": [
                { "type": "chunk", "time": 3, "chunk": { "type": "block-start", "index": 0, "blockType": "text" } },
                { "type": "text-chunks", "time0": 3, "index": 0, "dt": [], "texts": ["hello"] },
                { "type": "chunk", "time": 4, "chunk": { "type": "block-end", "index": 0, "block": { "type": "text", "text": "hello" } } },
                { "type": "chunk", "time": 4, "chunk": { "type": "finish", "reason": { "kind": "stop" } } }
            ]
        } },
        { "type": "step/end", "seq": 4, "time": 5, "data": { "turn": 1, "step": 1 } },
        { "type": "turn/end", "seq": 5, "time": 6, "data": { "turn": 1, "reason": { "kind": "completed" } } }
    ]))
}

/// A second turn continuing the log at `start`. (contract.ts: `secondTurn`.)
pub fn second_turn(start: u64) -> Vec<Entry> {
    entries(json!([
        { "type": "turn/start", "seq": start, "time": 9, "data": { "turn": 2 } },
        { "type": "turn/end", "seq": start + 1, "time": 10, "data": { "turn": 2, "reason": { "kind": "completed" } } }
    ]))
}

pub fn seqs(entries: &[Entry]) -> Vec<u64> {
    entries.iter().map(|entry| entry.seq.0).collect()
}

/// The lines a store logged.
#[derive(Clone, Default)]
pub struct Lines(Arc<Mutex<Vec<String>>>);

impl Lines {
    pub fn log(&self) -> Log {
        let lines = Arc::clone(&self.0);
        Arc::new(move |line: &str| lines.lock().unwrap().push(line.to_owned()))
    }

    pub fn taken(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// A persistence on `options` that logs nowhere.
pub async fn connect(options: ConnectOptions) -> PostgresSessionPersistence {
    PostgresSessionPersistence::connect(options, Lines::default().log())
        .await
        .expect("the store connects")
}
