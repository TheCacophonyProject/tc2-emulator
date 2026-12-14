//! The Celium ESL node on the HAT's UART (tc2-emu-uart's `/esl`): what tc2-hat-comms' at-esl
//! output sent it, and its registers.

use crate::{Confidence, LogSeq, Species, send_json, uart_url};
use chrono::{DateTime, Utc};
use reqwest::blocking::Client;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

/// One of the node's registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct EslRegister(pub u8);

impl EslRegister {
    /// Minutes at-esl waits after a classification before it sends another (unset or 0: 1).
    pub const PREDICTION_LOCKOUT_MINUTES: Self = Self(0x05);
    /// Hours between battery readings, with [`Self::READING_INTERVAL_MINUTES`] (both unset
    /// or 0: 3 hours).
    pub const READING_INTERVAL_HOURS: Self = Self(0x12);
    pub const READING_INTERVAL_MINUTES: Self = Self(0x13);
}

impl fmt::Display for EslRegister {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02x}", self.0)
    }
}

/// Written as its address in hex, as the control API has them.
impl Serialize for EslRegister {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for EslRegister {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        u8::from_str_radix(&text, 16).map(EslRegister).map_err(serde::de::Error::custom)
    }
}

/// What a command sent to the node asked for.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum EslCommand {
    /// `AT`.
    Wake,
    /// `AT+CAM`: a classification to report.
    Classification { label: Species, confidence: Confidence },
    /// `AT+CAMBAT`: the camera's battery voltage, in hundredths of a volt.
    Battery { centivolts: u32 },
    /// `AT+XCMD=mXX`: the node's registers from `row`.
    RegisterDump { row: u8 },
}

/// Which way a line in the node's log went.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EslDir {
    /// From the camera.
    Received,
    /// To the camera.
    Sent,
    /// From the camera, ignored as the node was silent.
    Dropped,
}

/// A line in the node's log.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EslLogEntry {
    pub seq: LogSeq,
    pub time: DateTime<Utc>,
    pub dir: EslDir,
    /// Unstuffed, without its CR, with bytes that aren't printable ASCII escaped.
    pub line: String,
    /// What a received command asked for, if the node understood it.
    pub command: Option<EslCommand>,
    /// Why a received command was answered with `E^RROR`.
    pub error: Option<String>,
}

/// The faults the node has been given.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EslFaults {
    /// Answers nothing.
    pub silent: bool,
    /// How many more commands (other than wakes) get `E^RROR`.
    pub error_replies: u32,
}

/// Faults to give the node. Those left as None are left as they are.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct EslFaultsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub silent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_replies: Option<u32>,
}

impl EslFaultsPatch {
    /// No faults.
    pub fn clear() -> Self {
        EslFaultsPatch { silent: Some(false), error_replies: Some(0) }
    }

    /// Answering the next `count` commands (other than wakes) with `E^RROR`.
    pub fn error_replies(count: u32) -> Self {
        EslFaultsPatch { error_replies: Some(count), ..Default::default() }
    }
}

/// The node's state (`GET /esl/state`).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EslState {
    /// The registers that are set (not 0xff).
    pub registers: BTreeMap<EslRegister, u8>,
    pub faults: EslFaults,
    /// The lines after the `since` it was read with.
    pub log: Vec<EslLogEntry>,
}

/// The Celium ESL node on the HAT's UART.
pub struct EslNode;

impl EslNode {
    pub fn state(since: LogSeq) -> anyhow::Result<EslState> {
        send_json(Client::new().get(format!("{}/esl/state", uart_url())).query(&[("since", since)]))
    }

    /// Where the node's log is up to, to read only what comes after this.
    pub fn mark() -> anyhow::Result<LogSeq> {
        Ok(Self::state(LogSeq::START)?.log.last().map_or(LogSeq::START, |entry| entry.seq))
    }

    /// The commands the node got after `since` and answered `O^K`, with where each is in the log.
    pub fn commands(since: LogSeq) -> anyhow::Result<Vec<(LogSeq, EslCommand)>> {
        Ok(Self::state(since)?
            .log
            .into_iter()
            .filter(|entry| entry.dir == EslDir::Received && entry.error.is_none())
            .filter_map(|entry| Some((entry.seq, entry.command?)))
            .collect())
    }

    /// The classifications the node got after `since`.
    pub fn classifications(since: LogSeq) -> anyhow::Result<Vec<(Species, Confidence)>> {
        Ok(Self::commands(since)?
            .into_iter()
            .filter_map(|(_, command)| match command {
                EslCommand::Classification { label, confidence } => Some((label, confidence)),
                _ => None,
            })
            .collect())
    }

    /// Sets registers, as the hub would over the network.
    pub fn set_registers(registers: &BTreeMap<EslRegister, u8>) -> anyhow::Result<()> {
        send_json::<Value>(
            Client::new().patch(format!("{}/esl/registers", uart_url())).json(registers),
        )?;
        Ok(())
    }

    /// Sets the faults `faults` has, leaving the rest as they are.
    pub fn set_faults(faults: &EslFaultsPatch) -> anyhow::Result<()> {
        send_json::<Value>(Client::new().patch(format!("{}/esl/faults", uart_url())).json(faults))?;
        Ok(())
    }
}
