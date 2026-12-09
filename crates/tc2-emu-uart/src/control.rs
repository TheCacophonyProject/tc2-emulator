//! HTTP API for tests to choose what's plugged into the UART, see what the camera sent it,
//! and make things happen at it:
//!
//! - `GET /device`: `{"device": "trap"}` (or `esl-node`, `capture`)
//! - `PUT /device` with `{"device": "esl-node"}`: plugs that in instead
//! - `/trap/...`: the trap (see `trap::control`)
//! - `/esl/...`: the ESL node (see `esl::control`)
//! - `/capture/...`: the capture (see `capture`)
//!
//! Each device's routes work whether or not it's plugged in.

use crate::SharedUart;
use crate::uart::Device;
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

pub fn router(uart: SharedUart) -> Router {
    Router::new()
        .route("/device", get(device).put(plug))
        .nest("/trap", crate::trap::control::router())
        .nest("/esl", crate::esl::control::router())
        .nest("/capture", crate::capture::router())
        .with_state(uart)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plugged {
    device: Device,
}

async fn device(State(uart): State<SharedUart>) -> Json<Plugged> {
    Json(Plugged { device: uart.lock().unwrap().device })
}

async fn plug(State(uart): State<SharedUart>, Json(plugged): Json<Plugged>) -> Json<Plugged> {
    let mut uart = uart.lock().unwrap();
    uart.plug(plugged.device);
    Json(Plugged { device: uart.device })
}
