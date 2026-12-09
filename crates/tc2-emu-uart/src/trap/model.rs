//! What the trap does: answers the camera's requests, keeps the files the camera
//! uploads, and runs spool-py's sequence (`run_sequence` in spool-py's src/util.py):
//! reset the spool (arming the cage first if there is one), wait armed for motion while
//! the camera enables it, trigger, then wait `spool_reset_delay_minutes` or run the cage
//! sequence, and reset again. A request for the spool or a door hands it over to manual
//! mode until it restarts. It sends the messages spool-py sends along the way.
//!
//! Like spool-py it reads its settings from the `config.json` the camera uploads, when it
//! starts: `observation_mode`, `spool_reset_delay_minutes`, `manual_mode_timeout_minutes`,
//! `motion_message_gap`, `cage_doors`, `cage_entry_timeout_minutes`, `cage_hold_hours`
//! and `cage_exit_wait_hours` (fractions are fine, for tests). The hardware's own timings
//! (the spool resetting, a door ratcheting) are short and fixed here.

use crate::log::{LogSeq, Sequence};
use crate::trap::frame::Message;
use base64::Engine;
use chrono::{DateTime, Duration as ChronoDuration, NaiveDateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, VecDeque};
use std::io::Read;
use std::time::{Duration, Instant};

/// How many messages the log keeps.
const LOG_LIMIT: usize = 5000;
/// How long the trap is silent for after a RESTART, as spool-py resets the board.
const RESTART_SILENCE: Duration = Duration::from_millis(1000);
/// How long resetting the spool takes (about 13 steps of a motor on a real trap).
const RESET_DURATION: Duration = Duration::from_millis(1000);
/// How long a manual request takes to finish (a door ratcheting takes about 20s on a real
/// trap).
const REQUEST_DURATION: Duration = Duration::from_millis(500);
/// spool-py's DEFAULT_ENABLE_SECONDS, for an ENABLE without a payload.
const DEFAULT_ENABLE_SECONDS: u64 = 300;

#[derive(Debug, Clone, Serialize)]
pub struct LogEntry {
    pub seq: LogSeq,
    pub time: DateTime<Utc>,
    /// `received` (from the camera), `sent` (to the camera), `dropped` (a line that
    /// didn't parse, or that the trap ignored: restarting, silent, or a fault).
    pub dir: &'static str,
    #[serde(flatten)]
    pub message: Option<Message>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
}

/// spool-py's user config, from `config.json`, with its defaults.
#[derive(Debug, Clone, Serialize)]
pub struct Config {
    pub observation_mode: bool,
    pub spool_reset_delay_minutes: f64,
    pub manual_mode_timeout_minutes: f64,
    pub motion_message_gap: f64,
    pub cage_doors: u64,
    pub cage_entry_timeout_minutes: f64,
    pub cage_hold_hours: f64,
    pub cage_exit_wait_hours: f64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            observation_mode: false,
            spool_reset_delay_minutes: 10.0,
            manual_mode_timeout_minutes: 30.0,
            motion_message_gap: 10.0,
            cage_doors: 0,
            cage_entry_timeout_minutes: 60.0,
            cage_hold_hours: 24.0,
            cage_exit_wait_hours: 24.0,
        }
    }
}

impl Config {
    /// As spool-py loads it: keys it knows override the defaults, anything else is
    /// ignored, and a file that doesn't parse leaves the defaults.
    fn load(data: Option<&Vec<u8>>) -> (Config, Map<String, Value>) {
        let mut config = Config::default();
        let raw: Map<String, Value> =
            data.and_then(|data| serde_json::from_slice(data).ok()).unwrap_or_default();
        let number = |key: &str| raw.get(key).and_then(Value::as_f64);
        if let Some(v) = raw.get("observation_mode").and_then(Value::as_bool) {
            config.observation_mode = v;
        }
        if let Some(v) = number("spool_reset_delay_minutes") {
            config.spool_reset_delay_minutes = v;
        }
        if let Some(v) = number("manual_mode_timeout_minutes") {
            config.manual_mode_timeout_minutes = v;
        }
        if let Some(v) = number("motion_message_gap") {
            config.motion_message_gap = v;
        }
        if let Some(v) = raw.get("cage_doors").and_then(Value::as_u64) {
            config.cage_doors = v;
        }
        if let Some(v) = number("cage_entry_timeout_minutes") {
            config.cage_entry_timeout_minutes = v;
        }
        if let Some(v) = number("cage_hold_hours") {
            config.cage_hold_hours = v;
        }
        if let Some(v) = number("cage_exit_wait_hours") {
            config.cage_exit_wait_hours = v;
        }
        (config, raw)
    }

    /// The config value as it was given, for payloads such as `HoldHours`.
    fn raw(raw: &Map<String, Value>, key: &str, default: u64) -> Value {
        raw.get(key).cloned().unwrap_or_else(|| json!(default))
    }
}

fn minutes(m: f64) -> Duration {
    Duration::from_secs_f64((m * 60.0).max(0.0))
}

fn hours(h: f64) -> Duration {
    Duration::from_secs_f64((h * 3600.0).max(0.0))
}

/// Faults tests can make (`PATCH /faults`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Faults {
    /// The trap doesn't answer or send anything, as if unplugged.
    #[serde(default)]
    pub silent: bool,
    /// Requests to ignore, as lost lines: how many more of each type.
    #[serde(default)]
    pub drop: BTreeMap<String, u32>,
    /// How many more replies to send with a bad checksum, so the camera can't read them.
    #[serde(default)]
    pub corrupt_replies: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultsPatch {
    silent: Option<bool>,
    drop: Option<BTreeMap<String, u32>>,
    corrupt_replies: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TrapState {
    Resetting,
    Armed,
    Triggered,
    DryTriggered,
    Cage,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CagePhase {
    Idle,
    WaitingForEntry,
    Holding,
    Exiting,
    Manual,
}

impl CagePhase {
    fn name(self) -> &'static str {
        match self {
            CagePhase::Idle => "IDLE",
            CagePhase::WaitingForEntry => "WAITING_FOR_ENTRY",
            CagePhase::Holding => "HOLDING",
            CagePhase::Exiting => "EXITING",
            CagePhase::Manual => "MANUAL",
        }
    }

    /// The cage commands that apply in the phase (CAGE_COMMANDS in spool-py).
    fn commands(self) -> &'static [&'static str] {
        match self {
            CagePhase::Holding => &["CAGE_HOLD", "CAGE_RELEASE", "CAGE_KILL"],
            CagePhase::Exiting => &["CAGE_WAIT", "CAGE_ESCAPED", "CAGE_KILLED"],
            _ => &[],
        }
    }
}

const MANUAL_REQUESTS: [&str; 7] =
    ["STOP", "RELEASE_SPOOL", "RESET_SPOOL", "OPEN_DOOR_1", "CLOSE_DOOR_1", "OPEN_DOOR_2", "CLOSE_DOOR_2"];
const CAGE_COMMANDS: [&str; 6] =
    ["CAGE_HOLD", "CAGE_RELEASE", "CAGE_KILL", "CAGE_WAIT", "CAGE_ESCAPED", "CAGE_KILLED"];

/// What the sequence is waiting for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The spool to finish resetting.
    Reset,
    /// `spool_reset_delay_minutes` after triggering (or dry triggering).
    TriggerWait,
    /// The external PIR to see an animal go into the cage.
    CageEntry,
    /// A command for the held animal, until `cage_hold_hours`.
    CageHold,
    /// The animal to leave the cage, until `cage_exit_wait_hours`.
    CageExit,
    /// Another manual request, until `manual_mode_timeout_minutes`.
    ManualTimeout,
}

pub struct Trap {
    pub faults: Faults,
    config: Config,
    raw_config: Map<String, Value>,
    state: TrapState,
    /// With a cage fitted.
    cage_phase: Option<CagePhase>,
    /// What the animal in the cage is having done to it, `RELEASE` or `KILL`.
    cage_action: &'static str,
    /// The manual request being run, or last run.
    request: Option<String>,
    /// When the camera's last ENABLE runs out, if it has sent one since the last DISABLE.
    enabled_until: Option<Instant>,
    /// While armed, the enable checks' last result and reasons, so ENABLED and DISABLED
    /// are only sent when they change (as spool-py's sequence does).
    armed_enabled: Option<bool>,
    armed_reasons: Option<String>,
    last_motion_message: Option<Instant>,
    /// The sequence's timer.
    waiting: Option<(Instant, Step)>,
    /// Messages to send when manual requests finish.
    reports: Vec<(Instant, &'static str, String)>,
    /// Committed files and `.tmp`/`.ztmp` ones, by name.
    files: BTreeMap<String, Vec<u8>>,
    /// The trap's clock, as an offset from the container's.
    clock_offset: ChronoDuration,
    clock_set: bool,
    /// Until when the trap is restarting and silent.
    restarting_until: Option<Instant>,
    restarts: u32,
    /// The status last sent as STATUS_CHANGED.
    last_status: Value,
    log: VecDeque<LogEntry>,
    /// Numbers the log's messages, shared with the UART's other devices.
    seq: Sequence,
    /// What has come in of a line that hasn't ended yet.
    partial: Vec<u8>,
    /// Lines to write to the camera.
    outbox: Vec<String>,
    /// While a request is being handled, the trap's own messages wait here until the reply
    /// has gone, as spool-py's UART thread replies before its main thread acts.
    deferred: Option<Vec<Message>>,
}

impl Trap {
    pub fn new(now: Instant, seq: Sequence) -> Self {
        let mut trap = Trap {
            faults: Faults::default(),
            config: Config::default(),
            raw_config: Map::new(),
            state: TrapState::Resetting,
            cage_phase: None,
            cage_action: "RELEASE",
            request: None,
            enabled_until: None,
            armed_enabled: None,
            armed_reasons: None,
            last_motion_message: None,
            waiting: None,
            reports: Vec::new(),
            files: BTreeMap::new(),
            clock_offset: ChronoDuration::zero(),
            clock_set: false,
            restarting_until: None,
            restarts: 0,
            last_status: Value::Null,
            log: VecDeque::new(),
            seq,
            partial: Vec::new(),
            outbox: Vec::new(),
            deferred: None,
        };
        trap.start(now);
        trap
    }

    /// The lines to write to the camera since the last call.
    pub fn take_outbox(&mut self) -> Vec<String> {
        std::mem::take(&mut self.outbox)
    }

    /// Bytes from the camera: each line, once it ends, is handled as a message.
    pub fn receive(&mut self, bytes: &[u8], now: Instant) {
        for byte in bytes {
            if *byte == b'\n' {
                if !self.partial.is_empty() {
                    let line = std::mem::take(&mut self.partial);
                    self.receive_line(&line, now);
                }
            } else {
                self.partial.push(*byte);
            }
        }
    }

    /// A new connection: what the trap sent while nothing was connected is lost, as is a
    /// line cut off part way, as on a real UART.
    pub fn connected(&mut self) {
        self.outbox.clear();
        self.partial.clear();
    }

    fn record(&mut self, dir: &'static str, message: Option<Message>, line: Option<String>) {
        let seq = self.seq.next();
        self.log.push_back(LogEntry { seq, time: Utc::now(), dir, message, line });
        while self.log.len() > LOG_LIMIT {
            self.log.pop_front();
        }
    }

    fn quiet(&self) -> bool {
        self.faults.silent || self.restarting_until.is_some()
    }

    fn send(&mut self, message: Message) {
        if self.quiet() {
            return;
        }
        log::debug!("-> {message:?}");
        let mut line = message.to_line();
        if message.id != 0 && self.faults.corrupt_replies > 0 {
            self.faults.corrupt_replies -= 1;
            // A flipped bit in the payload, so the checksum no longer matches.
            line = line.replacen('|', "}", 1);
            self.record("sent", Some(message), Some(line.trim_end().to_string()));
        } else {
            self.record("sent", Some(message), None);
        }
        self.outbox.push(line);
    }

    /// A message of the trap's own, with id 0.
    pub fn send_event(&mut self, kind: &str, payload: impl Into<String>) {
        let message = Message::new(0, kind, payload);
        match &mut self.deferred {
            Some(deferred) => deferred.push(message),
            None => self.send(message),
        }
    }

    fn send_json_event(&mut self, kind: &str, payload: Value) {
        self.send_event(kind, payload.to_string());
    }

    fn camera_enabled(&self, now: Instant) -> bool {
        self.enabled_until.is_some_and(|until| until > now)
    }

    /// The camera's enable check (`enable_check` in spool-py), the only one this models.
    fn enable_check(&self, now: Instant) -> (bool, &'static str) {
        match self.enabled_until {
            None => (false, "Camera set trap to disabled"),
            Some(until) if until <= now => (false, "Camera stopped enabling the trap"),
            Some(_) => (true, "Camera set trap to enabled"),
        }
    }

    /// The status as spool-py's `status_reply` makes it.
    fn status(&self, now: Instant) -> Value {
        let mut status = Map::new();
        status.insert("State".into(), json!(self.state));
        if self.state == TrapState::Armed {
            if let Some(enabled) = self.armed_enabled {
                status.insert("Enabled".into(), json!(enabled));
                if !enabled {
                    status.insert("DisabledReason".into(), json!(self.armed_reasons));
                }
            }
        }
        if let Some(request) = &self.request {
            status.insert("Request".into(), json!(request));
        }
        if let Some(phase) = self.cage_phase {
            status.insert("CagePhase".into(), json!(phase));
        }
        if self.config.observation_mode {
            status.insert("ObservationMode".into(), json!(true));
        }
        status.insert("CameraEnabled".into(), json!(self.camera_enabled(now)));
        Value::Object(status)
    }

    /// Powering up, or back from a restart: reads its config, then resets.
    fn start(&mut self, now: Instant) {
        (self.config, self.raw_config) = Config::load(self.files.get("config.json"));
        self.cage_phase = (self.config.cage_doors > 0).then_some(CagePhase::Idle);
        self.request = None;
        self.enabled_until = None;
        self.reports.clear();
        self.last_motion_message = None;
        self.reset(now);
    }

    /// Step 1: arm the cage and reset the spool.
    fn reset(&mut self, now: Instant) {
        self.state = TrapState::Resetting;
        self.armed_enabled = None;
        self.armed_reasons = None;
        if self.cage_phase.is_some() {
            self.cage_phase = Some(CagePhase::Idle);
        }
        self.waiting = Some((now + RESET_DURATION, Step::Reset));
    }

    /// Step 2: armed, waiting for motion while the enable checks pass.
    fn arm(&mut self) {
        self.state = TrapState::Armed;
        self.armed_enabled = None;
        self.armed_reasons = None;
        self.waiting = None;
    }

    /// Runs what's due: the end of a restart, the sequence's timers, the enable checks
    /// while armed, finished manual requests, and the status if it changed.
    pub fn tick(&mut self, now: Instant) {
        if let Some(until) = self.restarting_until {
            if now < until {
                return;
            }
            self.restarting_until = None;
            self.start(now);
        }
        if let Some((at, step)) = self.waiting {
            if at <= now {
                self.waiting = None;
                self.step_done(step, now);
            }
        }
        if self.state == TrapState::Armed {
            let (enabled, reason) = self.enable_check(now);
            if self.armed_enabled != Some(enabled) && enabled {
                self.send_event("ENABLED", "");
            }
            self.armed_enabled = Some(enabled);
            let reasons = (!enabled).then(|| reason.to_string());
            if !enabled && reasons != self.armed_reasons {
                self.send_event("DISABLED", reason);
            }
            self.armed_reasons = reasons;
        }
        let (due, later): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.reports).into_iter().partition(|(at, ..)| *at <= now);
        self.reports = later;
        for (_, kind, payload) in due {
            self.send_event(kind, payload);
        }
        // Sent on its own whenever it changes (spool-py checks every 100ms).
        let status = self.status(now);
        if status != self.last_status {
            self.last_status = status.clone();
            self.send_event("STATUS_CHANGED", status.to_string());
        }
    }

    fn step_done(&mut self, step: Step, now: Instant) {
        match step {
            Step::Reset => {
                self.send_event("SPOOL_RESET", "");
                self.arm();
            }
            Step::TriggerWait => {
                // Observation mode never released the spool, so it doesn't reset it.
                if self.state == TrapState::DryTriggered {
                    self.arm();
                } else {
                    self.reset(now);
                }
            }
            Step::CageEntry => {
                let waited = Config::raw(&self.raw_config, "cage_entry_timeout_minutes", 60);
                self.send_json_event("CAGE_NO_ENTRY", json!({ "WaitedMinutes": waited }));
                self.reset(now);
            }
            Step::CageHold => self.cage_open("CAGE_RELEASE", "timeout", now),
            Step::CageExit => self.cage_finished("TIMEOUT", now),
            Step::ManualTimeout => {
                self.send_event("MANUAL_MODE_TIMEOUT", "");
                self.restart(now);
            }
        }
    }

    fn restart(&mut self, now: Instant) {
        self.restarts += 1;
        self.restarting_until = Some(now + RESTART_SILENCE);
        self.waiting = None;
        self.reports.clear();
    }

    /// A line from the camera, without its newline.
    pub fn receive_line(&mut self, line: &[u8], now: Instant) {
        self.tick(now);
        let message = match crate::trap::frame::parse(line) {
            Ok(message) => message,
            Err(e) => {
                log::warn!("Dropped line {:?}: {e}", String::from_utf8_lossy(line));
                self.record("dropped", None, Some(String::from_utf8_lossy(line).into_owned()));
                return;
            }
        };
        if self.quiet() {
            self.record("dropped", Some(message), None);
            return;
        }
        if let Some(count) = self.faults.drop.get_mut(&message.kind).filter(|count| **count > 0) {
            *count -= 1;
            log::info!("Dropping {message:?} (fault)");
            self.record("dropped", Some(message), None);
            return;
        }
        log::debug!("<- {message:?}");
        self.record("received", Some(message.clone()), None);
        self.deferred = Some(Vec::new());
        let (kind, payload) = self.handle(&message, now);
        let deferred = self.deferred.take().unwrap_or_default();
        self.send(Message::new(message.id, kind, payload));
        for event in deferred {
            self.send(event);
        }
        // RESTART is answered before the trap goes quiet.
        if message.kind == "RESTART" {
            self.restart(now);
        }
    }

    /// Handles a request and returns the reply, as type and payload.
    fn handle(&mut self, message: &Message, now: Instant) -> (&'static str, String) {
        let payload = message.payload.as_str();
        let ack = ("ACK", String::new());
        let nack = |reason: String| ("NACK", reason);
        match message.kind.as_str() {
            "PING" | "RESTART" => ack,
            "ENABLE" => {
                let seconds =
                    if payload.is_empty() { Ok(DEFAULT_ENABLE_SECONDS) } else { payload.parse::<u64>() };
                match seconds {
                    Ok(seconds) => {
                        self.enabled_until = Some(now + Duration::from_secs(seconds));
                        ack
                    }
                    Err(_) => nack("ENABLE payload must be a number of seconds".into()),
                }
            }
            "DISABLE" => {
                self.enabled_until = None;
                ack
            }
            "STATUS" => ("STATUS_R", self.status(now).to_string()),
            "READ_TIME" => {
                let iso = self.clock().to_rfc3339_opts(SecondsFormat::Secs, true);
                ("READ_TIME_R", json!({ "UTC": iso, "Local": iso }).to_string())
            }
            "WRITE_TIME" => match NaiveDateTime::parse_from_str(payload, "%Y-%m-%d %H:%M:%S") {
                Ok(time) => {
                    self.clock_offset = time.and_utc() - Utc::now();
                    self.clock_set = true;
                    ack
                }
                Err(e) => nack(format!("bad time {payload:?}: {e}")),
            },
            "LS" => {
                let names: Vec<String> = if payload.is_empty() {
                    self.files.keys().cloned().collect()
                } else {
                    payload.split(',').map(file_name).collect()
                };
                let hashes: BTreeMap<_, _> = names
                    .into_iter()
                    .filter_map(|name| self.files.get(&name).map(|data| (name, hash(data))))
                    .collect();
                ("LS", serde_json::to_string(&hashes).unwrap())
            }
            "WRITE" => {
                let Some((name, lines)) = payload.split_once(',') else {
                    return nack("no file name".into());
                };
                let Ok(lines) = serde_json::from_str::<Vec<String>>(lines) else {
                    return nack("lines aren't a JSON list of strings".into());
                };
                let file = self.files.entry(file_name(name)).or_default();
                for line in lines {
                    file.extend_from_slice(line.as_bytes());
                    file.push(b'\n');
                }
                ack
            }
            "DECOMPRESS" => {
                let Some((src, dst)) = payload.split_once(',') else {
                    return nack("expected src,dst".into());
                };
                let (src, dst) = (file_name(src), file_name(dst));
                let Some(data) = self.files.get(&src) else {
                    return nack(format!("no file {src}"));
                };
                match decompress(data) {
                    Ok(data) => {
                        self.files.remove(&src);
                        self.files.insert(dst, data);
                        ack
                    }
                    Err(e) => nack(format!("decompressing {src}: {e}")),
                }
            }
            "DELETE" => {
                self.files.remove(&file_name(payload));
                ack
            }
            "DELETE_TMP" => {
                self.files.retain(|name, _| !name.ends_with(".tmp"));
                ack
            }
            "COMMIT" => {
                let tmp: Vec<String> =
                    self.files.keys().filter(|name| name.ends_with(".tmp")).cloned().collect();
                for name in tmp {
                    let data = self.files.remove(&name).unwrap();
                    self.files.insert(name.trim_end_matches(".tmp").to_string(), data);
                }
                ack
            }
            "MV" => {
                let Some((src, dst)) = payload.split_once(',') else {
                    return nack("expected src,dst".into());
                };
                match self.files.remove(&file_name(src)) {
                    Some(data) => {
                        self.files.insert(file_name(dst), data);
                        ack
                    }
                    None => nack(format!("no file {src}")),
                }
            }
            kind if MANUAL_REQUESTS.contains(&kind) => {
                self.manual_request(kind, now);
                ack
            }
            kind if CAGE_COMMANDS.contains(&kind) => {
                let Some(phase) = self.cage_phase else {
                    return ("BAD_KEY", String::new());
                };
                if (kind == "CAGE_KILL" || kind == "CAGE_KILLED") && self.config.cage_doors < 2 {
                    return nack(format!("{kind} can't be used as the cage only has the door to the spool"));
                }
                if !phase.commands().contains(&kind) {
                    return nack(format!("{kind} can't be used while the cage is {}", phase.name()));
                }
                self.cage_command(kind, now);
                ack
            }
            _ => nack(format!("unknown message type {}", message.kind)),
        }
    }

    /// A request for the spool or a door: the trap goes into manual mode, where it stays
    /// until it restarts, and reports when the request has finished.
    fn manual_request(&mut self, request: &str, now: Instant) {
        if self.state != TrapState::Manual {
            self.send_event("MANUAL_MODE", "");
            self.state = TrapState::Manual;
            self.armed_enabled = None;
            self.armed_reasons = None;
            if self.cage_phase.is_some() {
                self.cage_phase = Some(CagePhase::Manual);
            }
        }
        self.request = Some(request.to_string());
        let report = match request {
            "STOP" => ("STOPPED", String::new()),
            "RELEASE_SPOOL" => ("TRIGGERED", String::new()),
            "RESET_SPOOL" => ("SPOOL_RESET", String::new()),
            door if door.starts_with("OPEN_DOOR_") => {
                ("DOOR_OPENED", door.trim_start_matches("OPEN_DOOR_").to_string())
            }
            door => ("DOOR_CLOSED", door.trim_start_matches("CLOSE_DOOR_").to_string()),
        };
        // STOP interrupts whatever was running.
        self.reports.clear();
        self.reports.push((now + REQUEST_DURATION, report.0, report.1));
        self.waiting = (self.config.manual_mode_timeout_minutes > 0.0)
            .then(|| (now + minutes(self.config.manual_mode_timeout_minutes), Step::ManualTimeout));
    }

    fn cage_command(&mut self, command: &str, now: Instant) {
        match command {
            "CAGE_HOLD" => {
                let hold = Config::raw(&self.raw_config, "cage_hold_hours", 24);
                self.send_json_event("CAGE_HOLDING", json!({ "HoldHours": hold }));
                self.waiting = Some((now + hours(self.config.cage_hold_hours), Step::CageHold));
            }
            "CAGE_RELEASE" | "CAGE_KILL" => self.cage_open(command, "command", now),
            "CAGE_WAIT" => {
                let wait = Config::raw(&self.raw_config, "cage_exit_wait_hours", 24);
                self.send_json_event("CAGE_WAITING", json!({ "WaitHours": wait }));
                self.waiting = Some((now + hours(self.config.cage_exit_wait_hours), Step::CageExit));
            }
            // CAGE_ESCAPED, CAGE_KILLED
            result => self.cage_finished(&result["CAGE_".len()..].to_string(), now),
        }
    }

    /// Opens door 1 to let the animal out (CAGE_RELEASE) or door 2 to the kill mechanism
    /// (CAGE_KILL), then waits for it to leave.
    fn cage_open(&mut self, action: &str, reason: &str, now: Instant) {
        let wait = Config::raw(&self.raw_config, "cage_exit_wait_hours", 24);
        if action == "CAGE_RELEASE" {
            self.cage_action = "RELEASE";
            self.send_json_event("CAGE_RELEASING", json!({ "Reason": reason, "WaitHours": wait }));
        } else {
            self.cage_action = "KILL";
            self.send_json_event("CAGE_KILLING", json!({ "WaitHours": wait }));
        }
        self.cage_phase = Some(CagePhase::Exiting);
        self.waiting = Some((now + hours(self.config.cage_exit_wait_hours), Step::CageExit));
    }

    fn cage_finished(&mut self, result: &str, now: Instant) {
        let action = self.cage_action;
        self.send_json_event("CAGE_FINISHED", json!({ "Action": action, "Result": result }));
        self.reset(now);
    }

    /// The trap's PIR sees motion: it triggers if armed and the camera has enabled it.
    pub fn motion(&mut self, now: Instant) {
        self.tick(now);
        if self.state != TrapState::Armed {
            return;
        }
        let gap = Duration::from_secs_f64(self.config.motion_message_gap.max(0.0));
        if self.last_motion_message.is_none_or(|last| now.duration_since(last) > gap) {
            self.send_event("MOTION", "");
            self.last_motion_message = Some(now);
        }
        if !self.camera_enabled(now) {
            return;
        }
        self.armed_enabled = None;
        self.armed_reasons = None;
        let reset_delay = minutes(self.config.spool_reset_delay_minutes);
        if self.config.observation_mode {
            self.send_event("DRY_TRIGGERED", "");
            self.state = TrapState::DryTriggered;
            self.waiting = Some((now + reset_delay, Step::TriggerWait));
        } else if self.cage_phase.is_some() {
            self.send_event("TRIGGERED", "");
            self.state = TrapState::Cage;
            self.cage_phase = Some(CagePhase::WaitingForEntry);
            let timeout = minutes(self.config.cage_entry_timeout_minutes);
            self.waiting = Some((now + timeout, Step::CageEntry));
        } else {
            self.send_event("TRIGGERED", "");
            self.state = TrapState::Triggered;
            self.waiting = Some((now + reset_delay, Step::TriggerWait));
        }
        self.tick(now);
    }

    /// The external PIR, inside the cage, sees the animal: it's shut in and held. Returns
    /// whether the cage was waiting for one.
    pub fn cage_entry(&mut self, now: Instant) -> bool {
        self.tick(now);
        if self.cage_phase != Some(CagePhase::WaitingForEntry) {
            return false;
        }
        let hold = Config::raw(&self.raw_config, "cage_hold_hours", 24);
        self.cage_phase = Some(CagePhase::Holding);
        self.send_json_event("CAGE_CAPTURED", json!({ "HoldHours": hold }));
        self.waiting = Some((now + hours(self.config.cage_hold_hours), Step::CageHold));
        self.tick(now);
        true
    }

    pub fn update_faults(&mut self, patch: FaultsPatch) {
        if let Some(v) = patch.silent {
            self.faults.silent = v;
        }
        if let Some(v) = patch.drop {
            self.faults.drop = v;
        }
        if let Some(v) = patch.corrupt_replies {
            self.faults.corrupt_replies = v;
        }
    }

    /// Wipes the files, as a new trap.
    pub fn delete_files(&mut self) {
        self.files.clear();
    }

    fn clock(&self) -> DateTime<Utc> {
        Utc::now() + self.clock_offset
    }

    pub fn state(&self, now: Instant, since: LogSeq) -> Value {
        let files: BTreeMap<_, _> = self
            .files
            .iter()
            .map(|(name, data)| (name.clone(), json!({ "size": data.len(), "hash": hash(data) })))
            .collect();
        let config = self.files.get("config.json").map(|data| {
            serde_json::from_slice::<Value>(data).unwrap_or_else(|_| json!(String::from_utf8_lossy(data)))
        });
        json!({
            "status": self.status(now),
            "camera_enabled_for_secs": self.enabled_until.map(|until| until.saturating_duration_since(now).as_secs()),
            "restarting": self.restarting_until.is_some(),
            "restarts": self.restarts,
            "clock": self.clock().to_rfc3339_opts(SecondsFormat::Secs, true),
            "clock_set": self.clock_set,
            "running_config": self.config,
            "faults": self.faults,
            "files": files,
            "config": config,
            "log": self.log.iter().filter(|entry| entry.seq > since).collect::<Vec<_>>(),
        })
    }
}

/// The trap keeps its files flat, by name, as tc2-hat-comms uploads them.
fn file_name(name: &str) -> String {
    name.trim().trim_start_matches('/').to_string()
}

/// The hash `LS` reports: sha256, the first 10 hex digits.
fn hash(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    digest.iter().map(|b| format!("{b:02x}")).collect::<String>()[..10].to_string()
}

/// A `.ztmp` file: lines of base64 of raw deflate data.
fn decompress(data: &[u8]) -> anyhow::Result<Vec<u8>> {
    let text: String = String::from_utf8(data.to_vec())?.split_whitespace().collect();
    let compressed = base64::engine::general_purpose::STANDARD.decode(text)?;
    let mut out = Vec::new();
    flate2::read::DeflateDecoder::new(&compressed[..]).read_to_end(&mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::DeflateEncoder;
    use std::io::Write;

    /// A trap with `config` as its config.json, started and armed, with nothing sent yet.
    fn armed(config: Value) -> (Trap, Instant) {
        let now = Instant::now();
        let mut trap = Trap::new(now, Sequence::default());
        trap.files.insert("config.json".into(), config.to_string().into_bytes());
        trap.start(now);
        let now = now + RESET_DURATION;
        trap.tick(now);
        trap.take_outbox();
        (trap, now)
    }

    /// Sends a request and returns everything the trap sent, as `TYPE` or `TYPE payload`.
    fn request(trap: &mut Trap, kind: &str, payload: &str, now: Instant) -> Vec<String> {
        let line = Message::new(1, kind, payload).to_line();
        trap.receive_line(line.trim_end().as_bytes(), now);
        trap.tick(now);
        sent(trap)
    }

    fn sent(trap: &mut Trap) -> Vec<String> {
        trap.take_outbox()
            .iter()
            .filter_map(|line| crate::trap::frame::parse(line.trim_end().as_bytes()).ok())
            .filter(|m| m.kind != "STATUS_CHANGED")
            .map(|m| if m.payload.is_empty() { m.kind } else { format!("{} {}", m.kind, m.payload) })
            .collect()
    }

    fn state(trap: &Trap, now: Instant) -> Value {
        trap.state(now, LogSeq::END)["status"].clone()
    }

    #[test]
    fn upload_as_tc2_hat_comms_does() {
        let now = Instant::now();
        let mut trap = Trap::new(now, Sequence::default());
        let data = br#"{"cage_doors":2}"#;
        let mut encoder = DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(data).unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode(encoder.finish().unwrap());
        let (a, b) = encoded.split_at(5);

        assert_eq!(request(&mut trap, "LS", "config.json,config.json.ztmp,config.json.tmp", now), ["LS {}"]);
        for chunk in [a, b] {
            let payload = format!("config.json.ztmp,{}", serde_json::to_string(&[chunk]).unwrap());
            assert_eq!(request(&mut trap, "WRITE", &payload, now), ["ACK"]);
        }
        assert_eq!(request(&mut trap, "DECOMPRESS", "config.json.ztmp,config.json.tmp", now), ["ACK"]);
        let ls = request(&mut trap, "LS", "config.json.tmp", now);
        assert_eq!(ls, [format!("LS {}", json!({ "config.json.tmp": hash(data) }))]);
        assert_eq!(request(&mut trap, "COMMIT", "", now), ["ACK"]);
        assert_eq!(trap.state(now, LogSeq::START)["config"], json!({ "cage_doors": 2 }));
        // It takes effect when the trap restarts.
        assert_eq!(state(&trap, now).get("CagePhase"), None);
        request(&mut trap, "RESTART", "", now);
        trap.tick(now + RESTART_SILENCE);
        assert_eq!(state(&trap, now)["CagePhase"], "IDLE");
    }

    #[test]
    fn enabled_and_disabled_while_armed() {
        let (mut trap, now) = armed(json!({}));
        assert_eq!(request(&mut trap, "STATUS", "", now).len(), 1);
        assert_eq!(state(&trap, now)["DisabledReason"], "Camera set trap to disabled");
        assert_eq!(request(&mut trap, "ENABLE", "300", now), ["ACK", "ENABLED"]);
        // Renewed: nothing new.
        assert_eq!(request(&mut trap, "ENABLE", "300", now + Duration::from_secs(60)), ["ACK"]);
        assert_eq!(request(&mut trap, "DISABLE", "", now), ["ACK", "DISABLED Camera set trap to disabled"]);
        assert_eq!(request(&mut trap, "DISABLE", "", now), ["ACK"]);
        assert_eq!(request(&mut trap, "ENABLE", "10", now), ["ACK", "ENABLED"]);
        trap.tick(now + Duration::from_secs(11));
        assert_eq!(sent(&mut trap), ["DISABLED Camera stopped enabling the trap"]);
        assert_eq!(state(&trap, now + Duration::from_secs(11))["CameraEnabled"], false);
    }

    #[test]
    fn triggers_then_resets_after_the_delay() {
        let (mut trap, now) = armed(json!({ "spool_reset_delay_minutes": 0.5 }));
        trap.motion(now);
        assert_eq!(sent(&mut trap), ["MOTION"], "not enabled");
        request(&mut trap, "ENABLE", "300", now);
        trap.motion(now + Duration::from_secs(20));
        assert_eq!(sent(&mut trap), ["MOTION", "TRIGGERED"]);
        assert_eq!(state(&trap, now)["State"], "TRIGGERED");
        trap.tick(now + Duration::from_secs(49));
        assert_eq!(state(&trap, now)["State"], "TRIGGERED");
        trap.tick(now + Duration::from_secs(51));
        assert_eq!(state(&trap, now)["State"], "RESETTING");
        trap.tick(now + Duration::from_secs(53));
        assert_eq!(sent(&mut trap), ["SPOOL_RESET", "ENABLED"]);
        assert_eq!(state(&trap, now + Duration::from_secs(53))["State"], "ARMED");
    }

    #[test]
    fn observation_mode_dry_triggers() {
        let (mut trap, now) = armed(json!({ "observation_mode": true, "spool_reset_delay_minutes": 0.1 }));
        request(&mut trap, "ENABLE", "300", now);
        trap.motion(now);
        assert_eq!(sent(&mut trap), ["MOTION", "DRY_TRIGGERED"]);
        assert_eq!(state(&trap, now)["ObservationMode"], true);
        trap.tick(now + Duration::from_secs(7));
        // Back to armed without resetting the spool.
        assert_eq!(sent(&mut trap), ["ENABLED"]);
        assert_eq!(state(&trap, now + Duration::from_secs(7))["State"], "ARMED");
    }

    #[test]
    fn cage_kill() {
        let (mut trap, now) = armed(json!({ "cage_doors": 2, "cage_hold_hours": 0.01 }));
        request(&mut trap, "ENABLE", "300", now);
        assert_eq!(request(&mut trap, "CAGE_HOLD", "", now), ["NACK CAGE_HOLD can't be used while the cage is IDLE"]);
        trap.motion(now);
        assert_eq!(sent(&mut trap), ["MOTION", "TRIGGERED"]);
        assert_eq!(state(&trap, now)["CagePhase"], "WAITING_FOR_ENTRY");
        assert!(trap.cage_entry(now));
        assert_eq!(sent(&mut trap), [r#"CAGE_CAPTURED {"HoldHours":0.01}"#]);
        assert_eq!(request(&mut trap, "CAGE_WAIT", "", now), ["NACK CAGE_WAIT can't be used while the cage is HOLDING"]);
        assert_eq!(request(&mut trap, "CAGE_HOLD", "", now), ["ACK", r#"CAGE_HOLDING {"HoldHours":0.01}"#]);
        assert_eq!(request(&mut trap, "CAGE_KILL", "", now), ["ACK", r#"CAGE_KILLING {"WaitHours":24}"#]);
        assert_eq!(state(&trap, now)["CagePhase"], "EXITING");
        assert_eq!(
            request(&mut trap, "CAGE_KILLED", "", now),
            ["ACK", r#"CAGE_FINISHED {"Action":"KILL","Result":"KILLED"}"#]
        );
        trap.tick(now + RESET_DURATION);
        assert_eq!(sent(&mut trap), ["SPOOL_RESET", "ENABLED"]);
        assert_eq!(state(&trap, now + RESET_DURATION)["CagePhase"], "IDLE");
    }

    #[test]
    fn cage_times_out() {
        let config = json!({
            "cage_doors": 1, "cage_entry_timeout_minutes": 0.5,
            "cage_hold_hours": 0.01, "cage_exit_wait_hours": 0.01,
        });
        let (mut trap, now) = armed(config);
        request(&mut trap, "ENABLE", "3000", now);
        trap.motion(now);
        trap.tick(now + Duration::from_secs(31));
        assert_eq!(sent(&mut trap), ["MOTION", "TRIGGERED", r#"CAGE_NO_ENTRY {"WaitedMinutes":0.5}"#]);
        let now = now + Duration::from_secs(40);
        trap.tick(now);
        trap.motion(now + Duration::from_secs(11));
        trap.cage_entry(now + Duration::from_secs(11));
        sent(&mut trap);
        let now = now + Duration::from_secs(11);
        assert_eq!(
            request(&mut trap, "CAGE_KILL", "", now),
            ["NACK CAGE_KILL can't be used as the cage only has the door to the spool"]
        );
        trap.tick(now + Duration::from_secs(37));
        assert_eq!(sent(&mut trap), [r#"CAGE_RELEASING {"Reason":"timeout","WaitHours":0.01}"#]);
        trap.tick(now + Duration::from_secs(74));
        assert_eq!(sent(&mut trap), [r#"CAGE_FINISHED {"Action":"RELEASE","Result":"TIMEOUT"}"#]);
    }

    #[test]
    fn no_cage_commands_without_a_cage() {
        let (mut trap, now) = armed(json!({}));
        assert_eq!(request(&mut trap, "CAGE_HOLD", "", now), ["BAD_KEY"]);
    }

    #[test]
    fn manual_mode_until_it_times_out() {
        let (mut trap, now) = armed(json!({ "manual_mode_timeout_minutes": 0.1, "cage_doors": 2 }));
        request(&mut trap, "ENABLE", "300", now);
        assert_eq!(request(&mut trap, "OPEN_DOOR_2", "", now), ["ACK", "MANUAL_MODE"]);
        let status = state(&trap, now);
        assert_eq!((status["State"].as_str(), status["Request"].as_str()), (Some("MANUAL"), Some("OPEN_DOOR_2")));
        assert_eq!(status["CagePhase"], "MANUAL");
        assert_eq!(status.get("Enabled"), None);
        trap.tick(now + REQUEST_DURATION);
        assert_eq!(sent(&mut trap), ["DOOR_OPENED 2"]);
        // Motion does nothing in manual mode.
        trap.motion(now + Duration::from_secs(1));
        assert_eq!(sent(&mut trap), Vec::<String>::new());
        trap.tick(now + Duration::from_secs(7));
        assert_eq!(sent(&mut trap), ["MANUAL_MODE_TIMEOUT"]);
        assert_eq!(trap.state(now, LogSeq::START)["restarts"], 1);
        trap.tick(now + Duration::from_secs(9));
        assert_eq!(state(&trap, now)["State"], "RESETTING");
    }

    #[test]
    fn restart_goes_quiet_then_needs_enabling_again() {
        let (mut trap, now) = armed(json!({}));
        request(&mut trap, "ENABLE", "300", now);
        assert_eq!(request(&mut trap, "RESTART", "", now), ["ACK"]);
        assert_eq!(request(&mut trap, "PING", "", now + Duration::from_millis(100)), Vec::<String>::new());
        let later = now + Duration::from_secs(2);
        assert_eq!(request(&mut trap, "PING", "", later), ["ACK"]);
        assert_eq!(state(&trap, later)["CameraEnabled"], false);
        assert_eq!(trap.state(later, LogSeq::START)["restarts"], 1);
    }

    #[test]
    fn faults() {
        let (mut trap, now) = armed(json!({}));
        trap.update_faults(FaultsPatch {
            silent: None,
            drop: Some([("PING".to_string(), 1)].into()),
            corrupt_replies: Some(1),
        });
        assert_eq!(request(&mut trap, "PING", "", now), Vec::<String>::new());
        let line = Message::new(2, "PING", "").to_line();
        trap.receive_line(line.trim_end().as_bytes(), now);
        let out = trap.take_outbox();
        assert!(crate::trap::frame::parse(out[0].trim_end().as_bytes()).is_err(), "{out:?}");
        assert_eq!(request(&mut trap, "PING", "", now), ["ACK"]);
        trap.update_faults(FaultsPatch { silent: Some(true), drop: None, corrupt_replies: None });
        assert_eq!(request(&mut trap, "PING", "", now), Vec::<String>::new());
    }
}
