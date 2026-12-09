//! A Celium ESL node, as tc2-hat-comms' at-esl output talks to it (internal/tc2-hat-comms/
//! at-esl.go). It's modelled on what at-esl sends and expects back, as the node's firmware
//! isn't available here:
//!
//! - Commands end with a CR; LFs are ignored. `\r\rAT\r` wakes the node.
//! - `AT+CAM=<label>,<confidence>`: a classification to report.
//! - `AT+CAMBAT=<centivolts>`: the camera's battery voltage.
//! - `AT+XCMD=<command><CRC16>`: a command for the node itself, its body byte stuffed (0x7e
//!   before a 0x7e, CR, LF or ESC) and the CRC (CRC-16/X-25's polynomial, 0xffff in, low
//!   byte first) over the unstuffed command. `mXX` dumps 80 bytes of the node's registers
//!   from the row holding register XX, as rows like `10: ff 03 ...`.
//! - Each command is answered with `O^K`, or `E^RROR` if it isn't understood.
//!
//! The registers start unset (0xff). at-esl reads 0x05 (the minutes to wait between
//! classifications) and 0x12/0x13 (hours and minutes between battery readings).

use crate::log::{LogSeq, Sequence};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

const LOG_LIMIT: usize = 5000;
/// The byte that escapes the next one in an `AT+XCMD` body.
const STUFFING_FLAG: u8 = 0x7e;
/// How many bytes `mXX` dumps.
const DUMP_LENGTH: usize = 80;
const OK: &str = "O^K";
const ERROR: &str = "E^RROR";

/// What a command asked for, as the node understood it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    /// `AT`.
    Wake,
    /// `AT+CAM`.
    Classification { label: String, confidence: u8 },
    /// `AT+CAMBAT`.
    Battery { centivolts: u32 },
    /// `AT+XCMD=mXX`: the row of registers starting at `row`.
    RegisterDump { row: u8 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Dir {
    /// From the camera.
    Received,
    /// To the camera.
    Sent,
    /// From the camera, and ignored as the node is silent.
    Dropped,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogEntry {
    pub seq: LogSeq,
    pub time: DateTime<Utc>,
    pub dir: Dir,
    /// The line, unstuffed, without its CR, with bytes that aren't printable ASCII escaped.
    pub line: String,
    /// What a received command asked for, if the node understood it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<Command>,
    /// Why a received command was answered with `E^RROR`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Faults {
    /// Answers nothing, as if unplugged or asleep.
    #[serde(default)]
    pub silent: bool,
    /// How many more commands (other than wakes) to answer with `E^RROR`.
    #[serde(default)]
    pub error_replies: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultsPatch {
    silent: Option<bool>,
    error_replies: Option<u32>,
}

pub struct EslNode {
    registers: [u8; 256],
    faults: Faults,
    log: VecDeque<LogEntry>,
    seq: Sequence,
    /// The command so far, unstuffed.
    partial: Vec<u8>,
    /// Whether the last byte was the stuffing flag, so this one is taken as it is.
    escaped: bool,
    outbox: Vec<u8>,
}

impl EslNode {
    pub fn new(seq: Sequence) -> Self {
        EslNode {
            registers: [0xff; 256],
            faults: Faults::default(),
            log: VecDeque::new(),
            seq,
            partial: Vec::new(),
            escaped: false,
            outbox: Vec::new(),
        }
    }

    /// Bytes from the camera: each command is handled once its CR comes.
    pub fn receive(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if self.escaped {
                self.escaped = false;
                self.partial.push(byte);
            } else if byte == STUFFING_FLAG {
                self.escaped = true;
            } else if byte == b'\r' {
                let line = std::mem::take(&mut self.partial);
                if !line.is_empty() {
                    self.handle(&line);
                }
            } else if byte != b'\n' {
                self.partial.push(byte);
            }
        }
    }

    /// A new connection: a command cut off part way, and replies nobody read, are lost.
    pub fn connected(&mut self) {
        self.partial.clear();
        self.escaped = false;
        self.outbox.clear();
    }

    /// The bytes to write to the camera since the last call.
    pub fn take_outbox(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.outbox)
    }

    fn handle(&mut self, line: &[u8]) {
        let text = line.escape_ascii().to_string();
        if self.faults.silent {
            self.record(Dir::Dropped, text, None, None);
            return;
        }
        let parsed = parse(line);
        let command = parsed.as_ref().ok().cloned();
        let mut error = parsed.as_ref().err().cloned();
        if error.is_none() && command != Some(Command::Wake) && self.faults.error_replies > 0 {
            self.faults.error_replies -= 1;
            error = Some("an error reply, as the faults asked".into());
        }
        self.record(Dir::Received, text, command.clone(), error.clone());
        if error.is_some() {
            self.send(ERROR);
            return;
        }
        if let Some(Command::RegisterDump { row }) = command {
            for line in self.dump(row) {
                self.send(&line);
            }
        }
        self.send(OK);
    }

    /// `DUMP_LENGTH` bytes of registers from `row`, as rows of 16.
    fn dump(&self, row: u8) -> Vec<String> {
        let start = usize::from(row);
        let end = (start + DUMP_LENGTH).min(self.registers.len());
        self.registers[start..end]
            .chunks(16)
            .enumerate()
            .map(|(i, bytes)| {
                let values: Vec<String> = bytes.iter().map(|b| format!("{b:02x}")).collect();
                format!("{:02x}: {}", start + i * 16, values.join(" "))
            })
            .collect()
    }

    fn send(&mut self, line: &str) {
        self.outbox.extend_from_slice(line.as_bytes());
        self.outbox.extend_from_slice(b"\r\n");
        self.record(Dir::Sent, line.to_string(), None, None);
    }

    fn record(&mut self, dir: Dir, line: String, command: Option<Command>, error: Option<String>) {
        let seq = self.seq.next();
        self.log.push_back(LogEntry { seq, time: Utc::now(), dir, line, command, error });
        while self.log.len() > LOG_LIMIT {
            self.log.pop_front();
        }
    }

    /// Sets registers, as the hub would over the network.
    pub fn set_registers(&mut self, values: &BTreeMap<u8, u8>) {
        for (&register, &value) in values {
            self.registers[usize::from(register)] = value;
        }
    }

    pub fn update_faults(&mut self, patch: FaultsPatch) {
        if let Some(silent) = patch.silent {
            self.faults.silent = silent;
        }
        if let Some(error_replies) = patch.error_replies {
            self.faults.error_replies = error_replies;
        }
    }

    /// The registers that are set (not 0xff), faults, and the log after `since`.
    pub fn state(&self, since: LogSeq) -> Value {
        let registers: BTreeMap<String, u8> = self
            .registers
            .iter()
            .enumerate()
            .filter(|(_, value)| **value != 0xff)
            .map(|(register, value)| (format!("{register:02x}"), *value))
            .collect();
        json!({
            "registers": registers,
            "faults": self.faults,
            "log": self.log.iter().filter(|entry| entry.seq > since).collect::<Vec<_>>(),
        })
    }
}

/// What a command line (unstuffed, without its CR) asks for.
fn parse(line: &[u8]) -> Result<Command, String> {
    if line == b"AT" {
        return Ok(Command::Wake);
    }
    if let Some(body) = line.strip_prefix(b"AT+XCMD=") {
        return parse_xcmd(body);
    }
    let text = std::str::from_utf8(line).map_err(|_| "not text".to_string())?;
    if let Some(args) = text.strip_prefix("AT+CAMBAT=") {
        let centivolts = args.parse().map_err(|_| format!("a battery reading of {args:?}"))?;
        return Ok(Command::Battery { centivolts });
    }
    if let Some(args) = text.strip_prefix("AT+CAM=") {
        let (label, confidence) = args.split_once(',').ok_or_else(|| format!("no confidence in {args:?}"))?;
        if label.is_empty() {
            return Err("no label".into());
        }
        let confidence: u8 = confidence.parse().map_err(|_| format!("a confidence of {confidence:?}"))?;
        if confidence > 100 {
            return Err(format!("a confidence of {confidence}"));
        }
        return Ok(Command::Classification { label: label.to_string(), confidence });
    }
    Err("not a command the node knows".into())
}

/// An `AT+XCMD` body (unstuffed): the command and its CRC.
fn parse_xcmd(body: &[u8]) -> Result<Command, String> {
    let Some(split) = body.len().checked_sub(2) else {
        return Err("no CRC".into());
    };
    let (command, crc) = body.split_at(split);
    if crc != crc16(command) {
        return Err(format!("a CRC of {:02x}{:02x}, not {:02x?}", crc[0], crc[1], crc16(command)));
    }
    match command {
        [b'm', high, _low] => {
            let digit = char::from(*high).to_digit(16).ok_or("a register dump of a row that isn't hex")?;
            // The node ignores the low digit: the dump starts at the row's start.
            Ok(Command::RegisterDump { row: (digit as u8) << 4 })
        }
        _ => Err(format!("an XCMD of {:?}", command.escape_ascii().to_string())),
    }
}

/// The CRC at-esl and the node use (CRC-16 with the reversed CCITT polynomial, starting at
/// 0xffff, not inverted), low byte first.
pub fn crc16(bytes: &[u8]) -> [u8; 2] {
    let mut crc: u16 = 0xffff;
    for &byte in bytes {
        let mut byte = byte;
        for _ in 0..8 {
            let bit = (crc ^ u16::from(byte)) & 1;
            crc >>= 1;
            if bit == 1 {
                crc ^= 0x8408;
            }
            byte >>= 1;
        }
    }
    crc.to_le_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command as at-esl sends it: stuffed, with the CRC, and a CR.
    fn xcmd(command: &str) -> Vec<u8> {
        let mut body = command.as_bytes().to_vec();
        body.extend_from_slice(&crc16(command.as_bytes()));
        let mut line = b"AT+XCMD=".to_vec();
        for byte in body {
            if [STUFFING_FLAG, b'\r', b'\n', 0x1b].contains(&byte) {
                line.push(STUFFING_FLAG);
            }
            line.push(byte);
        }
        line.push(b'\r');
        line
    }

    fn replies(node: &mut EslNode) -> String {
        String::from_utf8(node.take_outbox()).unwrap()
    }

    #[test]
    fn a_classification_is_acknowledged() {
        let mut node = EslNode::new(Sequence::default());
        node.receive(b"\r\rAT\r");
        assert_eq!(replies(&mut node), "O^K\r\n");
        node.receive(b"AT+CAM=possum,90\r");
        assert_eq!(replies(&mut node), "O^K\r\n");
        let state = node.state(LogSeq::START);
        let commands: Vec<_> = state["log"].as_array().unwrap().iter().filter_map(|e| e.get("command")).collect();
        assert_eq!(commands, [&json!({ "type": "wake" }), &json!({ "type": "classification", "label": "possum", "confidence": 90 })]);
    }

    #[test]
    fn bad_commands_get_an_error() {
        let mut node = EslNode::new(Sequence::default());
        for line in [&b"AT+CAM=possum\r"[..], b"AT+CAM=possum,101\r", b"AT+FOO\r", b"AT+XCMD=m00xx\r"] {
            node.receive(line);
            assert_eq!(replies(&mut node), "E^RROR\r\n", "{}", line.escape_ascii());
        }
    }

    /// at-esl's own example: register 0x05 is the lockout in minutes, read from a dump of
    /// row 0 (`m00`), and 0x12/0x13 from row 1 (`m10`).
    #[test]
    fn registers_are_dumped_by_row() {
        let mut node = EslNode::new(Sequence::default());
        node.set_registers(&BTreeMap::from([(0x05, 2), (0x12, 3), (0x13, 0x1e)]));
        node.receive(&xcmd("m00"));
        let dump = replies(&mut node);
        let lines: Vec<&str> = dump.lines().collect();
        assert_eq!(lines.len(), 6, "{dump}");
        assert_eq!(lines[0], "00: ff ff ff ff ff 02 ff ff ff ff ff ff ff ff ff ff");
        assert_eq!(lines[1], "10: ff ff 03 1e ff ff ff ff ff ff ff ff ff ff ff ff");
        assert_eq!(lines[5], "O^K");
        // The low digit is ignored, as on the node.
        node.receive(&xcmd("m12"));
        assert!(replies(&mut node).starts_with("10: ff ff 03 1e"));
    }

    /// A stuffed CR is part of the command rather than its end, as a CRC byte can be.
    #[test]
    fn stuffed_bytes_are_taken_as_they_are() {
        let mut node = EslNode::new(Sequence::default());
        node.receive(b"AT+CAM=po\x7e\rssum,90\r");
        assert_eq!(replies(&mut node), "O^K\r\n");
        let state = node.state(LogSeq::START);
        assert_eq!(state["log"][0]["command"]["label"], "po\rssum");
    }

    #[test]
    fn the_crc_matches_at_esl() {
        // CRC-16/X-25 without its final inversion: the check value for "123456789" is
        // 0x906e ^ 0xffff = 0x6f91.
        assert_eq!(crc16(b"123456789"), 0x6f91u16.to_le_bytes());
    }

    #[test]
    fn a_silent_node_answers_nothing_and_errors_can_be_injected() {
        let mut node = EslNode::new(Sequence::default());
        node.update_faults(FaultsPatch { silent: Some(true), error_replies: None });
        node.receive(b"AT\r");
        assert_eq!(replies(&mut node), "");
        node.update_faults(FaultsPatch { silent: Some(false), error_replies: Some(1) });
        node.receive(b"AT\rAT+CAM=cat,80\rAT+CAM=cat,80\r");
        assert_eq!(replies(&mut node), "O^K\r\nE^RROR\r\nO^K\r\n");
    }
}
