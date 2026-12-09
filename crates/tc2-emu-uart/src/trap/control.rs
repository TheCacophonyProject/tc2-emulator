//! The trap's part of the control API, under `/trap`: what the camera sent the trap, and
//! things happening at the trap.
//!
//! - `GET /trap/state?since=N`: the trap's status, files (with the hashes `LS` reports),
//!   the committed `config.json`, its clock, restarts, settings, and the message log
//!   (both directions, after sequence number N if given)
//! - `POST /trap/motion`: PIR motion. Triggers the trap if it's armed and the camera has
//!   enabled it
//! - `POST /trap/cage/entry`: the external PIR sees an animal go into the cage, after the
//!   spool has triggered with a cage fitted (`cage_doors` in its config.json). 409 if
//!   the cage isn't waiting for one
//! - `POST /trap/event` with `{"type": "SPOOL_RESET_FAILED", "payload": "..."}`: the trap
//!   sends a message of its own (id 0), such as an error
//! - `PATCH /trap/faults` with any of `silent` (answers nothing, as if unplugged), `drop`
//!   (`{"TYPE": n}`: ignore the next n requests of a type, as lost lines) and
//!   `corrupt_replies` (n: the next n replies have a bad checksum)
//! - `DELETE /trap/files`: wipes the trap's files, as a new trap
//!
//! What the trap does otherwise (observation mode, the cage, its timings) comes from the
//! config.json the camera uploads, as on a real trap.

use crate::SharedUart;
use crate::log::LogSeq;
use crate::trap::model::FaultsPatch;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::Value;
use std::time::Instant;

pub fn router() -> Router<SharedUart> {
    Router::new()
        .route("/state", get(state))
        .route("/motion", post(motion))
        .route("/cage/entry", post(cage_entry))
        .route("/event", post(event))
        .route("/faults", patch(faults))
        .route("/files", delete(delete_files))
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
    Json(uart.lock().unwrap().trap.state(Instant::now(), since.since))
}

async fn motion(State(uart): State<SharedUart>) -> Json<Value> {
    let mut uart = uart.lock().unwrap();
    let trap = &mut uart.trap;
    trap.motion(Instant::now());
    Json(trap.state(Instant::now(), LogSeq::END))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    payload: String,
}

async fn event(State(uart): State<SharedUart>, Json(event): Json<Event>) -> Json<Value> {
    let mut uart = uart.lock().unwrap();
    let trap = &mut uart.trap;
    trap.send_event(&event.kind, event.payload);
    Json(trap.state(Instant::now(), LogSeq::END))
}

async fn cage_entry(State(uart): State<SharedUart>) -> (StatusCode, Json<Value>) {
    let mut uart = uart.lock().unwrap();
    let trap = &mut uart.trap;
    let entered = trap.cage_entry(Instant::now());
    let code = if entered { StatusCode::OK } else { StatusCode::CONFLICT };
    (code, Json(trap.state(Instant::now(), LogSeq::END)))
}

async fn faults(State(uart): State<SharedUart>, Json(patch): Json<FaultsPatch>) -> Json<Value> {
    let mut uart = uart.lock().unwrap();
    let trap = &mut uart.trap;
    trap.update_faults(patch);
    Json(trap.state(Instant::now(), LogSeq::END))
}

async fn delete_files(State(uart): State<SharedUart>) -> Json<Value> {
    let mut uart = uart.lock().unwrap();
    let trap = &mut uart.trap;
    trap.delete_files();
    Json(trap.state(Instant::now(), LogSeq::END))
}
