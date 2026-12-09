//! The ESL node's part of the control API, under `/esl`:
//!
//! - `GET /esl/state?since=N`: the registers that are set (hex addresses), faults, and the
//!   log (both directions, with what each received command asked for), after N if given
//! - `PATCH /esl/registers` with `{"05": 2}`: sets registers, as the hub would
//! - `PATCH /esl/faults` with any of `silent` (answers nothing) and `error_replies` (n: the
//!   next n commands other than wakes get `E^RROR`)

use crate::SharedUart;
use crate::esl::model::FaultsPatch;
use crate::log::LogSeq;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::{get, patch};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

pub fn router() -> Router<SharedUart> {
    Router::new()
        .route("/state", get(state))
        .route("/registers", patch(registers))
        .route("/faults", patch(faults))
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
    Json(uart.lock().unwrap().esl.state(since.since))
}

async fn registers(
    State(uart): State<SharedUart>,
    Json(values): Json<BTreeMap<String, u8>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let values = values
        .into_iter()
        .map(|(register, value)| {
            u8::from_str_radix(&register, 16)
                .map(|register| (register, value))
                .map_err(|_| (StatusCode::BAD_REQUEST, format!("register {register:?} isn't a hex byte")))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let mut uart = uart.lock().unwrap();
    uart.esl.set_registers(&values);
    Ok(Json(uart.esl.state(LogSeq::END)))
}

async fn faults(State(uart): State<SharedUart>, Json(patch): Json<FaultsPatch>) -> Json<Value> {
    let mut uart = uart.lock().unwrap();
    uart.esl.update_faults(patch);
    Json(uart.esl.state(LogSeq::END))
}
