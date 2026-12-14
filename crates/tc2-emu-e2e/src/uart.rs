//! What's plugged into the HAT's UART (tc2-emu-uart): a trap, a Celium ESL node, or a
//! capture of what's written, and where its log is up to.

use crate::{send_json, uart_url};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};

/// A place in the UART's log: the sequence number of a message, counting up from 1 for as
/// long as the emulator runs, across all the devices. Reading a device's log after one gives
/// only the messages that came later.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LogSeq(u64);

impl LogSeq {
    /// Before the first message: reading after it gives the whole log the device has kept.
    pub const START: Self = Self(0);
    /// After every message: reading after it gives none of the log, for the rest of the state.
    pub const END: Self = Self(u64::MAX);
}

/// A device that can be plugged into the UART, one for each of tc2-hat-comms' serial outputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UartDevice {
    /// A trap running spool-py, for trap-control.
    Trap,
    /// A Celium ESL node, for at-esl.
    EslNode,
    /// Only listens, keeping each line, for json-out.
    Capture,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plugged {
    device: UartDevice,
}

/// tc2-emu-uart's device switch.
pub struct Uart;

impl Uart {
    /// What's plugged in.
    pub fn device() -> anyhow::Result<UartDevice> {
        Ok(send_json::<Plugged>(Client::new().get(format!("{}/device", uart_url())))?.device)
    }

    /// Unplugs what's there and plugs in `device`.
    pub fn plug(device: UartDevice) -> anyhow::Result<()> {
        send_json::<Plugged>(
            Client::new().put(format!("{}/device", uart_url())).json(&Plugged { device }),
        )?;
        Ok(())
    }
}
