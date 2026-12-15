//! The emulated HAT's control API (tc2-emu-hw), for what a test does to the hardware, or
//! reads from it, without going through the guest.
//!
//! Its state is deserialized into types, so a missing or malformed field fails the request
//! that read it, rather than reading as `null`.

use crate::{hardware_url, send_json};
use chrono::{DateTime, Utc};
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::{Value, json};

/// What the ATtiny is given by the world (tc2-emu-hw's `attiny::Inputs`).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttinyInputs {
    pub hv_battery_volts: f32,
    pub lv_battery_volts: f32,
    pub rtc_battery_volts: f32,
    pub minutes_since_interaction: u8,
    /// When clear, tc2-hat-attiny powers the Pi off once nothing else needs it on.
    pub rp2040_wants_pi_on: bool,
}

/// The ATtiny's inputs, and the register values the Pi wrote.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttinyState {
    pub inputs: AttinyInputs,
    /// tc2-hat-attiny's camera state; 3 is powered off.
    pub camera_state: u8,
    pub camera_connection: u8,
    pub pi_commands: u8,
    pub tc2_agent_state: u8,
}

/// The PCF8563 RTC.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RtcState {
    pub time: DateTime<Utc>,
}

/// What the AHT20 measures.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Aht20State {
    pub temperature_celsius: f64,
    pub humidity_percent: f64,
}

/// The emulated HAT's state (`GET /state`).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HardwareState {
    pub attiny: AttinyState,
    pub rtc: RtcState,
    pub aht20: Aht20State,
    /// The Pi's power is cut (QEMU shut down).
    pub pi_off: bool,
    /// The RP2040 has put itself to sleep until its alarm.
    pub rp2040_asleep: bool,
    pub time_warp: bool,
}

/// The emulated HAT's control API.
pub struct Hardware;

impl Hardware {
    pub fn state() -> anyhow::Result<HardwareState> {
        send_json(Client::new().get(format!("{}/state", hardware_url())))
    }

    /// While the Pi and the RP2040 are both off, the RTC jumps to its alarm rather than
    /// waiting for it.
    pub fn set_time_warp(enabled: bool) -> anyhow::Result<()> {
        send_json::<Value>(
            Client::new()
                .put(format!("{}/time-warp", hardware_url()))
                .json(&json!({ "enabled": enabled })),
        )?;
        Ok(())
    }

    /// Sets the main (HV) battery's voltage, which tc2-hat-attiny reads every 2 minutes.
    pub fn set_hv_battery_volts(volts: f32) -> anyhow::Result<()> {
        send_json::<Value>(
            Client::new()
                .patch(format!("{}/attiny", hardware_url()))
                .json(&json!({ "hv_battery_volts": volts })),
        )?;
        Ok(())
    }

    /// Sets what the HAT's AHT20 sensor reads, as `None` leaves each as it is. tc2-hat-temp
    /// samples it every 5 seconds in the emulator (once a minute on a camera).
    pub fn set_aht20(
        temperature_celsius: Option<f64>,
        humidity_percent: Option<f64>,
    ) -> anyhow::Result<()> {
        send_json::<Value>(Client::new().patch(format!("{}/aht20", hardware_url())).json(
            &json!({ "temperature_celsius": temperature_celsius, "humidity_percent": humidity_percent }),
        ))?;
        Ok(())
    }

    /// Restores the RP2040's power if it has put itself to sleep until its alarm, as
    /// the firmware does for an audio only device, even with the Pi on. The agent can't
    /// reach it until then.
    pub fn wake_rp2040() -> anyhow::Result<()> {
        send_json::<Value>(Client::new().put(format!("{}/rp2040/wake", hardware_url())))?;
        Ok(())
    }

    /// Freezes the emulated RP2040 so that it stops answering, as a hung chip does, or lets it
    /// go. Reprogramming it from the guest (as tc2-agent does when it never connects) releases
    /// it too.
    pub fn freeze_rp2040(frozen: bool) -> anyhow::Result<()> {
        send_json::<Value>(
            Client::new()
                .put(format!("{}/rp2040/freeze", hardware_url()))
                .json(&json!({ "frozen": frozen })),
        )?;
        Ok(())
    }

    /// The RTC's time.
    pub fn rtc_now() -> anyhow::Result<DateTime<Utc>> {
        Ok(Self::state()?.rtc.time)
    }

    pub fn pi_is_off() -> anyhow::Result<bool> {
        Ok(Self::state()?.pi_off)
    }
}
