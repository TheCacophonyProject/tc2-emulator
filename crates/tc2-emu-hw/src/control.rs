//! HTTP API for tests to inspect and change the emulated hardware.
//!
//! - `GET /`, a page listing these
//! - `GET /state`
//! - `GET /time`, the emulated RTC's time as epoch seconds with milliseconds, which
//!   the guest sets its clock from (the RTC itself only has whole seconds)
//! - `PATCH /attiny` with any of the fields of [`attiny::Inputs`]
//! - `PATCH /aht20` with any of the fields of [`aht20::Inputs`]
//! - `PUT /rtc/time` with `{"time": "<RFC 3339>"}`
//! - `PUT /time-warp` with `{"enabled": true}`: while the Pi and the RP2040 are both
//!   powered off, the RTC jumps to its alarm instead of waiting for it
//! - `PUT /rp2040/wake`: the RP2040's power is restored before its alarm, as if someone
//!   removed and restored the power to the device. Without it, an RP2040 that has put
//!   itself to sleep (the firmware does that for an audio only device, even with the Pi on)
//!   can't be reached until the alarm.
//! - `PUT /rp2040/freeze` with `{"frozen": true}`: the emulated RP2040 (tc2-firmware-emu, a
//!   process in this container) stops answering, as a hung chip does, until `{"frozen": false}`
//!   or the guest reprograms it (the guest's stand-in `openocd` unfreezes it, as programming
//!   a real chip gets it going again).

use crate::hat::{Hat, State};
use crate::{aht20, attiny};
use axum::extract::State as Shared;
use axum::routing::{get, patch, put};
use axum::response::Html;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::sync::{Arc, Mutex};

pub type SharedHat = Arc<Mutex<Hat>>;

pub fn router(hat: SharedHat) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/state", get(state))
        .route("/time", get(time))
        .route("/attiny", patch(patch_attiny))
        .route("/aht20", patch(patch_aht20))
        .route("/rtc/time", put(put_rtc_time))
        .route("/time-warp", put(put_time_warp))
        .route("/rp2040/wake", put(put_rp2040_wake))
        .route("/rp2040/freeze", put(put_rp2040_freeze))
        .with_state(hat)
}

const INDEX: &str = r#"<!doctype html>
<meta charset="utf-8">
<title>TC2 emulator hardware control API</title>
<body style="font-family: sans-serif; max-width: 42em; margin: 2em auto">
<h1>TC2 emulator hardware control API</h1>
<p>This controls the emulated hardware (ATtiny, RTC, AHT20, EEPROM). The
device's management interface is on <a href="http://localhost:8080">port 8080</a>.</p>
<ul>
<li><a href="/state"><code>GET /state</code></a>: the hardware's current state</li>
<li><code>PATCH /attiny</code>: JSON with any of the ATtiny inputs, e.g. <code>{"hv_battery_volts": 11.2}</code></li>
<li><code>PATCH /aht20</code>: JSON with any of the AHT20 inputs, e.g. <code>{"temperature_celsius": 35}</code></li>
<li><code>PUT /rtc/time</code>: <code>{"time": "2027-01-01T09:00:00Z"}</code></li>
<li><code>PUT /time-warp</code>: <code>{"enabled": true}</code>, to skip the time the Pi and RP2040 are both off</li>
<li><code>PUT /rp2040/wake</code>: restore the RP2040's power before its alarm</li>
<li><code>PUT /rp2040/freeze</code>: <code>{"frozen": true}</code> hangs the RP2040 until <code>false</code> (or the guest reprograms it)</li>
</ul>
</body>
"#;

async fn index() -> Html<&'static str> {
    Html(INDEX)
}

async fn state(Shared(hat): Shared<SharedHat>) -> Json<State> {
    Json(hat.lock().unwrap().state())
}

async fn time(Shared(hat): Shared<SharedHat>) -> String {
    let time = hat.lock().unwrap().rtc.time();
    format!("{}.{:03}", time.timestamp(), time.timestamp_subsec_millis())
}

async fn patch_attiny(
    Shared(hat): Shared<SharedHat>,
    Json(patch): Json<attiny::InputsPatch>,
) -> Json<State> {
    let mut hat = hat.lock().unwrap();
    hat.attiny.update_inputs(patch);
    Json(hat.state())
}

async fn patch_aht20(
    Shared(hat): Shared<SharedHat>,
    Json(patch): Json<aht20::InputsPatch>,
) -> Json<State> {
    let mut hat = hat.lock().unwrap();
    hat.aht20.update_inputs(patch);
    Json(hat.state())
}

#[derive(Deserialize)]
struct RtcTime {
    time: DateTime<Utc>,
}

async fn put_rtc_time(Shared(hat): Shared<SharedHat>, Json(body): Json<RtcTime>) -> Json<State> {
    let mut hat = hat.lock().unwrap();
    hat.rtc.set_time(body.time);
    Json(hat.state())
}

#[derive(Deserialize)]
struct TimeWarp {
    enabled: bool,
}

async fn put_rp2040_wake(Shared(hat): Shared<SharedHat>) -> Json<State> {
    let mut hat = hat.lock().unwrap();
    hat.rp2040_asleep = false;
    Json(hat.state())
}

async fn put_time_warp(Shared(hat): Shared<SharedHat>, Json(body): Json<TimeWarp>) -> Json<State> {
    let mut hat = hat.lock().unwrap();
    hat.time_warp = body.enabled;
    Json(hat.state())
}

#[derive(Deserialize)]
struct Freeze {
    frozen: bool,
}

/// The emulated RP2040's process, `tc2-firmware-emu`, which runs beside this one.
fn firmware_pids() -> Vec<i32> {
    let Ok(procs) = std::fs::read_dir("/proc") else { return Vec::new() };
    procs
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
        .filter(|pid| {
            // The first argument of the command line; a process name is cut to 15 characters.
            std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|cmdline| {
                let arg0 = cmdline.split(|b| *b == 0).next().unwrap_or_default();
                arg0.rsplit(|b| *b == b'/').next() == Some(b"tc2-firmware-emu".as_slice())
            })
        })
        .collect()
}

async fn put_rp2040_freeze(Json(freeze): Json<Freeze>) -> Result<Json<serde_json::Value>, String> {
    let pids = firmware_pids();
    if pids.is_empty() {
        return Err("no tc2-firmware-emu process".into());
    }
    let signal = if freeze.frozen { libc::SIGSTOP } else { libc::SIGCONT };
    for pid in pids {
        // SAFETY: kill(2) with a pid and a signal number touches no memory.
        if unsafe { libc::kill(pid, signal) } != 0 {
            return Err(format!("kill {pid}: {}", std::io::Error::last_os_error()));
        }
    }
    log::info!("RP2040 {}", if freeze.frozen { "frozen" } else { "released" });
    Ok(Json(serde_json::json!({ "frozen": freeze.frozen })))
}
