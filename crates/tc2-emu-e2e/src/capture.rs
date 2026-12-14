//! The capture on the HAT's UART (tc2-emu-uart's `/capture`): the lines tc2-hat-comms wrote,
//! for json-out.

use crate::{Confidence, LogSeq, Species, send_json, uart_url};
use anyhow::Context;
use chrono::{DateTime, Utc};
use reqwest::blocking::Client;
use serde::Deserialize;
use std::collections::BTreeMap;

/// A line written to the capture.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapturedLine {
    pub seq: LogSeq,
    pub time: DateTime<Utc>,
    /// Without its CR LF.
    pub line: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CaptureState {
    log: Vec<CapturedLine>,
}

/// The capture on the HAT's UART.
pub struct Capture;

impl Capture {
    /// The lines written after `since`.
    pub fn lines(since: LogSeq) -> anyhow::Result<Vec<CapturedLine>> {
        let state: CaptureState = send_json(
            Client::new().get(format!("{}/capture/state", uart_url())).query(&[("since", since)]),
        )?;
        Ok(state.log)
    }

    /// Where the capture's log is up to, to read only the lines after this.
    pub fn mark() -> anyhow::Result<LogSeq> {
        Ok(Self::lines(LogSeq::START)?.last().map_or(LogSeq::START, |line| line.seq))
    }
}

/// What tc2-hat-comms' json-out output writes for each classification while recording
/// (internal/tc2-hat-comms/json-out.go), one per line.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JsonOutMessage {
    /// Always `classification`.
    #[serde(rename = "type")]
    pub kind: String,
    pub data: JsonOutClassification,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JsonOutClassification {
    /// Every species the prediction scored above 0, with its score.
    pub species: BTreeMap<Species, Confidence>,
    /// The confidence in the species the track was classified as.
    pub confidence: Confidence,
}

impl CapturedLine {
    /// The line as a json-out message.
    pub fn json_out(&self) -> anyhow::Result<JsonOutMessage> {
        serde_json::from_str(&self.line)
            .with_context(|| format!("reading {:?} as a json-out message", self.line))
    }
}
