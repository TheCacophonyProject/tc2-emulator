//! What the tests of tc2-hat-comms' outputs (trap.rs, simple_output.rs, json_out.rs,
//! at_esl.rs) share: setting a device up with trap settings and an output, classifications,
//! and events.
//!
//! The trap settings come from the portal through config sync into `[trap]`, which every
//! output reads (guest/patches/tc2-hat-controller/0004; the release reads the species from
//! `[comms]`, which nothing writes since go-config v1.37.0). `[comms]` turns the output on
//! and picks it, as Sidekick does. The durations and the trap's own config.json aren't on
//! the portal; the tests set them on the device, as Sidekick does.
//!
//! Classifications are signals sent with guest/bin/tc2-emu-track, as the classifier sends
//! them, rather than from recordings. Events are checked at event-reporter rather than the
//! API (see `wait_for_event`).

#![allow(dead_code)] // Each test file uses some of it.

use chrono::{DateTime, Utc};
use serde_json::json;
use std::thread::sleep;
use std::time::Duration;
use tc2_emu_e2e::{
    CommsOut, CommsSettings, Confidence, DeviceTrapSettings, Guest, LoggedInEntity,
    PortalTrapSettings, Species, TestDevice, Uart, UartDevice, wait_for,
};

/// Config sync takes under 20s (see config_sync.rs); tc2-hat-comms then restarts 5s
/// after it exits on the config change, and on the trap's first connection uploads its
/// software, about 16 files.
pub const TIMEOUT: Duration = Duration::from_secs(90);
/// How long to wait to see that a classification changed nothing. tc2-hat-comms acts
/// on one in well under a second.
pub const NO_CHANGE: Duration = Duration::from_secs(5);
/// The trap and protect durations the timeout tests use.
pub const DURATION: Duration = Duration::from_secs(15);
/// When nothing comes in, tc2-hat-comms only re-checks every 10s, so a protect duration
/// running out is acted on up to this much later.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(10);
/// Polling and ssh add a little to a measured time. Times are measured from when
/// tc2-emu-track has sent the signal, as it can wait for a restarting classifier first.
pub const SLACK: Duration = Duration::from_secs(3);

/// Sends a classification for a track, as the classifier does while recording (a
/// Tracking signal).
pub fn classify(species: Species, confidence: Confidence) -> anyhow::Result<()> {
    Guest::run(&format!(
        "/opt/tc2-emu/guest/tc2-emu-track {} {}",
        species.label(),
        confidence.as_percent()
    ))?;
    Ok(())
}

/// Sends a classification for a track, as the classifier does when post-processing a
/// finished recording (a TrackingReprocessed signal).
pub fn classify_reprocessed(species: Species, confidence: Confidence) -> anyhow::Result<()> {
    Guest::run(&format!(
        "/opt/tc2-emu/guest/tc2-emu-track --reprocessed {} {}",
        species.label(),
        confidence.as_percent()
    ))?;
    Ok(())
}

/// Sets the trap settings on the portal and waits for them to reach the device.
pub fn set_portal_trap(device: &TestDevice, trap: &PortalTrapSettings) -> anyhow::Result<()> {
    device.admin().update_device_settings(device.device_id, json!({ "trap": trap }))?;
    // Nothing prompts a sync of a portal change on a device except a config change
    // there, so make one, as the config_sync tests do.
    device.managementd.trigger_config_sync()?;
    wait_for("the portal's trap settings to reach the device", TIMEOUT, || {
        let got = device.managementd.trap_config()?;
        Ok((got.enabled == trap.enabled
            && got.default_state == trap.default_state
            && got.target_species == trap.target)
            .then_some(()))
    })
}

/// Waits for tc2-hat-comms to make a `kind` event and pass it to event-reporter.
///
/// Not checked at the API: under `make e2e` the emulated clock is hours ahead of the
/// host's (`E2E_START_TIME`), and the API discards events more than 10 minutes in the
/// future. And event-reporter rate limits every trap event type (after 5 of a type each
/// within 3 minutes of the last, until there's a 3 minute gap), which the tests, sharing
/// one device, easily reach; a rate limited event still counts here.
pub fn wait_for_event(kind: &str, since: DateTime<Utc>) -> anyhow::Result<()> {
    wait_for(&format!("a {kind} event"), TIMEOUT, || {
        let journal = Guest::journal_since("event-reporter", since)?;
        if journal.contains(&format!("Rate limited '{kind}' event")) {
            println!("event-reporter rate limited a {kind} event");
            return Ok(Some(()));
        }
        Ok(journal.contains(&format!("Adding new '{kind}' event")).then_some(()))
    })
}

/// Waits for tc2-hat-comms (started since `since`) to log `message`.
pub fn wait_for_comms_log(what: &str, since: DateTime<Utc>, message: &str) -> anyhow::Result<()> {
    wait_for(what, TIMEOUT, || {
        Ok(Guest::journal_since("tc2-hat-comms", since)?.contains(message).then_some(()))
    })
}

/// Turning comms on starts the classifier. Until it serves its labels, tc2-hat-comms
/// reads predictions with its default labels, and once it does, with the classifier's,
/// so classifications sent while it starts can be read with the wrong labels.
pub fn wait_for_classifier_labels() -> anyhow::Result<()> {
    wait_for("the classifier to serve its labels", Duration::from_secs(180), || {
        let (_, labels) = Guest::run_any(
            "busctl --system call org.cacophony.thermalrecorder /org/cacophony/thermalrecorder \
             org.cacophony.thermalrecorder ClassificationLabels",
        )?;
        Ok((labels.starts_with("a{ias} ") && !labels.starts_with("a{ias} 0")).then_some(()))
    })
}

/// A device set up for an output.
pub struct Comms<T> {
    pub device: TestDevice,
    /// The guest's clock when the test started, for its journal.
    pub start: DateTime<Utc>,
    /// The guest's clock just before comms was turned on, for tc2-hat-comms' journal.
    pub comms_started: DateTime<Utc>,
    /// What `prepare` returned.
    pub prepared: T,
}

/// A new device with the portal's trap settings `portal` and `[trap]` keys `device_trap`
/// set on the device (durations, `config` for a trap), `plugged` plugged into the UART,
/// and comms turned on running `output`, after `prepare` (e.g. faults). Waits only for
/// comms to be turned on; what it does then depends on the output.
pub fn set_up_comms<T>(
    portal: &PortalTrapSettings,
    device_trap: &DeviceTrapSettings,
    plugged: UartDevice,
    output: CommsOut,
    prepare: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<Comms<T>> {
    set_up_comms_with(portal, device_trap, plugged, CommsSettings::on(output), prepare)
}

/// As [`set_up_comms`], turning comms on with `comms`, which can have species for at-esl.
pub fn set_up_comms_with<T>(
    portal: &PortalTrapSettings,
    device_trap: &DeviceTrapSettings,
    plugged: UartDevice,
    comms: CommsSettings,
    prepare: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<Comms<T>> {
    let device = TestDevice::set_up()?;
    println!("Device {} in project {}", device.device_id, device.project);
    let start = Guest::now()?;

    // Comms off while the settings change, so that it starts afresh with them.
    // On a freshly registered device comms may be running (as a trap), and it takes a
    // while to restart; until it has, it would act on the settings below and write to the UART.
    let was_on = device.managementd.comms_config()?.enable;
    let turning_off = Guest::now()?;
    device.managementd.set_comms(CommsSettings::off())?;
    if was_on {
        wait_for_comms_log("comms to turn off", turning_off, "Comms disabled")?;
    }
    set_portal_trap(&device, portal)?;
    // The device keeps its [trap] when it moves to a new project, so set all of it.
    device.managementd.set_config("trap", serde_json::to_value(device_trap)?)?;
    Uart::plug(plugged)?;
    sleep(Duration::from_secs(1));

    let prepared = prepare()?;
    let comms_started = Guest::now()?;
    device.managementd.set_comms(comms)?;
    Ok(Comms { device, start, comms_started, prepared })
}
