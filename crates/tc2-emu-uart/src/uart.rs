//! What's plugged into the UART: one device at a time takes the camera's bytes and answers.
//! The others keep their state (the trap its files, the node its registers) until they're
//! plugged in again, and the trap's timers keep running.

use crate::capture::Capture;
use crate::esl::model::EslNode;
use crate::log::Sequence;
use crate::trap::model::Trap;
use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Device {
    /// A trap running spool-py, for trap-control.
    Trap,
    /// A Celium ESL node, for at-esl.
    EslNode,
    /// Only listens, for json-out.
    Capture,
}

pub struct Uart {
    pub device: Device,
    pub trap: Trap,
    pub esl: EslNode,
    pub capture: Capture,
}

impl Uart {
    /// A trap plugged in, as a TC2 for trapping has.
    pub fn new(now: Instant) -> Self {
        let seq = Sequence::default();
        Uart {
            device: Device::Trap,
            trap: Trap::new(now, seq.clone()),
            esl: EslNode::new(seq.clone()),
            capture: Capture::new(seq),
        }
    }

    /// Unplugs the device and plugs in `device`, which starts afresh on the line.
    pub fn plug(&mut self, device: Device) {
        self.device = device;
        self.connected();
    }

    /// A new connection to the guest: the plugged in device loses what was in flight.
    pub fn connected(&mut self) {
        match self.device {
            Device::Trap => self.trap.connected(),
            Device::EslNode => self.esl.connected(),
            Device::Capture => self.capture.connected(),
        }
    }

    pub fn receive(&mut self, bytes: &[u8], now: Instant) {
        match self.device {
            Device::Trap => self.trap.receive(bytes, now),
            Device::EslNode => self.esl.receive(bytes),
            Device::Capture => self.capture.receive(bytes),
        }
    }

    /// What the plugged in device has to send the camera. What an unplugged trap sends goes
    /// nowhere.
    pub fn take_outbox(&mut self) -> Vec<u8> {
        let trap = self.trap.take_outbox();
        match self.device {
            Device::Trap => trap.concat().into_bytes(),
            Device::EslNode => self.esl.take_outbox(),
            Device::Capture => Vec::new(),
        }
    }

    pub fn tick(&mut self, now: Instant) {
        self.trap.tick(now);
    }
}
