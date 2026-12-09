//! Something that only listens on the UART, keeping each line it's sent: for tc2-hat-comms'
//! json-out output, which only writes. Under `/capture`:
//!
//! - `GET /capture/state?since=N`: the lines (without their CR LF), after N if given

use crate::SharedUart;
use crate::log::{LogSeq, Sequence};
use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::VecDeque;

const LOG_LIMIT: usize = 5000;

#[derive(Debug, Clone, Serialize)]
pub struct LogEntry {
    pub seq: LogSeq,
    pub time: DateTime<Utc>,
    /// The line, with any bytes that aren't UTF-8 replaced by U+FFFD.
    pub line: String,
}

pub struct Capture {
    log: VecDeque<LogEntry>,
    seq: Sequence,
    partial: Vec<u8>,
}

impl Capture {
    pub fn new(seq: Sequence) -> Self {
        Capture { log: VecDeque::new(), seq, partial: Vec::new() }
    }

    /// Bytes from the camera: each line is kept once its LF comes.
    pub fn receive(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if byte == b'\n' {
                let mut line = std::mem::take(&mut self.partial);
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                let seq = self.seq.next();
                self.log.push_back(LogEntry { seq, time: Utc::now(), line: String::from_utf8_lossy(&line).into_owned() });
                while self.log.len() > LOG_LIMIT {
                    self.log.pop_front();
                }
            } else {
                self.partial.push(byte);
            }
        }
    }

    /// A new connection: a line cut off part way is lost.
    pub fn connected(&mut self) {
        self.partial.clear();
    }

    pub fn state(&self, since: LogSeq) -> Value {
        json!({ "log": self.log.iter().filter(|entry| entry.seq > since).collect::<Vec<_>>() })
    }
}

pub fn router() -> Router<SharedUart> {
    Router::new().route("/state", get(state))
}

#[derive(Deserialize)]
struct Since {
    #[serde(default = "since_start")]
    since: LogSeq,
}

fn since_start() -> LogSeq {
    LogSeq::START
}

async fn state(State(uart): State<SharedUart>, Query(since): Query<Since>) -> Json<Value> {
    Json(uart.lock().unwrap().capture.state(since.since))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_kept_without_their_line_ending() {
        let mut capture = Capture::new(Sequence::default());
        capture.receive(b"{\"type\":\"classification\"}\r\n{\"a\"");
        capture.receive(b":1}\r\n");
        let state = capture.state(LogSeq::START);
        let lines: Vec<_> = state["log"].as_array().unwrap().iter().map(|e| e["line"].clone()).collect();
        assert_eq!(lines, [json!("{\"type\":\"classification\"}"), json!("{\"a\":1}")]);
    }
}
