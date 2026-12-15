//! An RP2040 that hangs while the Pi is on. tc2-agent, with no frames from it, waits 20 times
//! 10 seconds (2 for an emulated RP2040) and then reprograms it, which gets it running again, and exits cleanly for systemd
//! to restart it. If it did that within the hour (`/home/pi/last-rp2040-reprogram`) it only
//! exits, and a chip that stays hung goes round again.
//!
//! The emulated RP2040 is frozen through tc2-emu-hw. The agent's reprogramming is the camera's
//! (`tc2-hat-rp2040`, which makes a `programmingRP2040` event), but for the openocd it runs,
//! which in the emulator is a stand-in that succeeds and releases the frozen chip. Both tests
//! wait out the agent's 40 seconds.
//!
//! Needs a freshly started emulator and the Cacophony API; run with `make e2e`.

use chrono::{DateTime, Utc};
use std::time::Duration;
use tc2_emu_e2e::{Guest, Hardware, TestDevice, wait_for};

/// Long enough for 20 attempts at 2 seconds, and the programmer's 15 or so.
const HANG_TIMEOUT: Duration = Duration::from_secs(150);
const REPROGRAM_FILE: &str = "/home/pi/last-rp2040-reprogram";

/// Lets go of the RP2040 however the test ends.
struct Unfreeze;
impl Drop for Unfreeze {
    fn drop(&mut self) {
        let _ = Hardware::freeze_rp2040(false);
    }
}

fn journal_has(unit: &str, since: DateTime<Utc>, message: &str) -> anyhow::Result<bool> {
    Ok(Guest::journal_since(unit, since)?.contains(message))
}

/// A device in high power mode with an always-on window, so that it records, which is the
/// state the agent waits for frames in.
fn set_up() -> anyhow::Result<TestDevice> {
    let device = TestDevice::set_up()?;
    device.managementd.set_always_on()?;
    Ok(device)
}

/// Waits for tc2-agent to be started and in touch with the RP2040 again after `since`.
fn wait_for_agent_to_reach_rp2040(since: DateTime<Utc>) -> anyhow::Result<()> {
    wait_for("tc2-agent to get the RP2040's startup handshake", Duration::from_secs(120), || {
        Ok(journal_has("tc2-agent", since, "Got startup handshake")?.then_some(()))
    })
}

#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn a_hung_rp2040_is_reprogrammed() -> anyhow::Result<()> {
    let _device = set_up()?;
    let _unfreeze = Unfreeze;
    // No reprogramming within the hour, as on a camera that hasn't had a hang.
    Guest::run(&format!("sudo rm -f {REPROGRAM_FILE}"))?;
    let since = Guest::now()?;
    Hardware::freeze_rp2040(true)?;

    wait_for("the agent to reprogram the RP2040", HANG_TIMEOUT, || {
        Ok(journal_has("event-reporter", since, "Adding new 'programmingRP2040' event")?
            .then_some(()))
    })?;

    // It's the camera's flow: the agent ran the programmer, left its mark, and exited cleanly
    // (so systemd didn't count a failure, and service-watcher had none to report).
    wait_for("the agent to restart and reach the RP2040", Duration::from_secs(120), || {
        Ok(journal_has("tc2-agent", since, "Got startup handshake")?.then_some(()))
    })?;
    let agent = Guest::journal_since("tc2-agent", since)?;
    assert!(agent.contains("Updated RP2040 firmware."), "the agent didn't run the programmer:\n{agent}");
    assert!(!agent.contains("Failed to reprogram"), "the programmer failed:\n{agent}");
    Guest::run(&format!("test -s {REPROGRAM_FILE}"))?;
    let (_, result) = Guest::run_any("systemctl show tc2-agent -p Result --value")?;
    assert_eq!(result.trim(), "success", "tc2-agent's last run failed");
    assert!(
        !journal_has("service-watcher", since, "Service failed. unitName: tc2-agent")?,
        "the agent's exit was reported as a failure"
    );
    Ok(())
}

#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn a_second_hang_within_the_hour_only_restarts_the_agent() -> anyhow::Result<()> {
    let _device = set_up()?;
    let _unfreeze = Unfreeze;
    // It reprogrammed just now.
    Guest::run(&format!("date +%s | sudo tee {REPROGRAM_FILE}"))?;
    let since = Guest::now()?;
    Hardware::freeze_rp2040(true)?;

    wait_for("the agent to give up and restart", HANG_TIMEOUT, || {
        Ok(journal_has(
            "tc2-agent",
            since,
            "Failed to connect to rp2040 frame serving, restarting tc2-agent",
        )?
        .then_some(()))
    })?;
    // No reprogramming this time, and it's still not a failure.
    let agent = Guest::journal_since("tc2-agent", since)?;
    assert!(!agent.contains("Updated RP2040 firmware."), "reprogrammed within the hour:\n{agent}");
    assert!(
        !journal_has("event-reporter", since, "Adding new 'programmingRP2040' event")?,
        "a programming event within the hour"
    );
    assert!(
        !journal_has("service-watcher", since, "Service failed. unitName: tc2-agent")?,
        "the agent's exit was reported as a failure"
    );

    // Still hung, the chip lets go when whoever freezes it does, and the agent finds it. A
    // handshake from before doesn't count, hence the new `since`.
    let released = Guest::now()?;
    Hardware::freeze_rp2040(false)?;
    wait_for_agent_to_reach_rp2040(released)
}
