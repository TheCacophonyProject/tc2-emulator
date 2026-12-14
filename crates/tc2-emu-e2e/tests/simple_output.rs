//! tc2-hat-comms' simple output: a high or low level on the UART's TX pin (GPIO14, driven
//! as a plain GPIO) for whether a trap should be active, for something like a relay on a
//! gate. It acts on classifications as trap-control does (target and protect species, the
//! default state, the trap and protect durations), from the same `[trap]` settings. See
//! common/mod.rs for how they and the classifications get to tc2-hat-comms.
//!
//! The emulated Pi's GPIOs are a gpio-mockup chip numbered as the Pi's, so the level is read
//! from the guest's gpiolib debugfs. Nothing is written to the UART itself, which the
//! capture checks.
//!
//! Needs a freshly started emulator and the Cacophony API; run with `make e2e`.

mod common;

use common::{
    CHECK_INTERVAL, DURATION, NO_CHANGE, SLACK, TIMEOUT, classify, set_portal_trap, set_up_comms,
    wait_for_classifier_labels, wait_for_comms_log, wait_for_event,
};
use std::thread::sleep;
use std::time::Instant;
use tc2_emu_e2e::{
    Capture, CommsOut, CommsSettings, Confidence, DeviceTrapSettings, Guest, PortalTrapSettings,
    Species, TestDevice, UartDevice, wait_for,
};

/// GPIO14's level, if something is driving it as an output: what gpiolib's debugfs says,
/// e.g. ` gpio-14  (                    |sysfs               ) out hi`.
fn output_level() -> anyhow::Result<Option<bool>> {
    let gpios = Guest::run("sudo cat /sys/kernel/debug/gpio")?;
    let Some(line) = gpios.lines().find(|line| line.trim_start().starts_with("gpio-14 ")) else {
        return Ok(None);
    };
    let state =
        line.rsplit_once(')').map_or("", |(_, state)| state).split_whitespace().collect::<Vec<_>>();
    Ok(match state.as_slice() {
        ["out", "hi", ..] => Some(true),
        ["out", "lo", ..] => Some(false),
        _ => None,
    })
}

/// Waits for GPIO14 to be driven `high` (or low), and returns when it was seen so.
fn wait_for_level(what: &str, high: bool) -> anyhow::Result<Instant> {
    wait_for(what, TIMEOUT, || Ok((output_level()? == Some(high)).then(Instant::now)))
}

/// Checks GPIO14 stays `high` (or low) for a while.
fn assert_level_stays(what: &str, high: bool) -> anyhow::Result<()> {
    let until = Instant::now() + NO_CHANGE;
    while Instant::now() < until {
        assert_eq!(output_level()?, Some(high), "{what}");
        sleep(std::time::Duration::from_millis(500));
    }
    Ok(())
}

/// A new device running the simple output with the portal's trap settings `portal` and
/// trap and protect durations of `duration`, once it's driving GPIO14.
fn set_up(
    portal: &PortalTrapSettings,
    duration: std::time::Duration,
) -> anyhow::Result<(TestDevice, chrono::DateTime<chrono::Utc>, tc2_emu_e2e::LogSeq)> {
    let durations = DeviceTrapSettings {
        trap_duration: duration,
        protect_duration: duration,
        ..Default::default()
    };
    let comms =
        set_up_comms(portal, &durations, UartDevice::Capture, CommsOut::Simple, Capture::mark)?;
    wait_for_comms_log(
        "the simple output to start",
        comms.comms_started,
        "Running simple output.",
    )?;
    wait_for_classifier_labels()?;
    Ok((comms.device, comms.start, comms.prepared))
}

/// Armed by default, with a 15s protect duration: the output goes high once comms starts; a
/// kiwi takes it low, and a possum while the kiwi is protected doesn't raise it; it goes high
/// again once the protect duration has passed, up to 10s late, as the simple output only
/// re-checks every 10s when nothing comes in. Nothing is written to the UART.
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn armed_output_is_lowered_by_a_protected_species_until_the_protect_duration_passes()
-> anyhow::Result<()> {
    let portal = PortalTrapSettings::armed()
        .target(Species::Possum, Confidence::percent(80))
        .protect(Species::Kiwi, Confidence::percent(70));
    let (device, start, before_comms) = set_up(&portal, DURATION)?;
    wait_for_level("the output to go high, as the trap is armed", true)?;
    wait_for_event("enablingTrap", start)?;

    classify(Species::Kiwi, Confidence::percent(75))?;
    let kiwi = Instant::now();
    wait_for_level("a kiwi to take the output low", false)?;
    wait_for_event("disablingTrap", start)?;
    classify(Species::Possum, Confidence::percent(95))?;
    assert_level_stays("a possum while a kiwi is protected", false)?;

    let high = wait_for_level("the output to go high after the protect duration", true)?;
    let protected = high - kiwi;
    println!("Low for {protected:?}");
    assert!(
        protected >= DURATION - SLACK,
        "high again after {protected:?}, before the protect duration"
    );
    assert!(protected <= DURATION + CHECK_INTERVAL + SLACK, "high again after {protected:?}");

    let written = Capture::lines(before_comms)?;
    assert!(written.is_empty(), "the simple output wrote to the UART: {written:?}");
    device.managementd.set_comms(CommsSettings::off())?;
    Ok(())
}

/// Safe by default, with a 20s trap duration: the output stays low; a possum below its
/// confidence, or a species in neither list, leaves it low; a possum raises it for the trap
/// duration (the simple output waits for exactly that); and turned off on the portal, it's
/// low and a possum doesn't raise it.
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn safe_output_is_raised_by_a_target_species_until_the_trap_duration_passes() -> anyhow::Result<()>
{
    let duration = std::time::Duration::from_secs(20);
    let portal = PortalTrapSettings::safe()
        .target(Species::Possum, Confidence::percent(80))
        .protect(Species::Kiwi, Confidence::percent(70));
    let (device, _, _) = set_up(&portal, duration)?;
    wait_for_level("the output to be driven low, as the trap is safe", false)?;

    classify(Species::Possum, Confidence::percent(70))?;
    classify(Species::Cat, Confidence::percent(99))?;
    assert_level_stays("a possum below its confidence, or a cat", false)?;

    classify(Species::Possum, Confidence::percent(90))?;
    let possum = Instant::now();
    wait_for_level("a possum to raise the output", true)?;
    let low = wait_for_level("the output to go low after the trap duration", false)?;
    let enabled = low - possum;
    println!("High for {enabled:?}");
    assert!(enabled >= duration - SLACK, "low again after {enabled:?}, before the trap duration");
    assert!(enabled <= duration + SLACK, "low again after {enabled:?}");

    // Turned off on the portal: tc2-hat-comms restarts with the new settings.
    let since = Guest::now()?;
    let off =
        PortalTrapSettings::safe().target(Species::Possum, Confidence::percent(80)).disabled();
    set_portal_trap(&device, &off)?;
    wait_for_comms_log(
        "tc2-hat-comms to restart with the trap turned off",
        since,
        "Running simple output.",
    )?;
    wait_for_classifier_labels()?;
    wait_for_level("the output to be low with the trap turned off", false)?;
    classify(Species::Possum, Confidence::percent(95))?;
    assert_level_stays("a possum with the trap turned off", false)?;

    device.managementd.set_comms(CommsSettings::off())?;
    Ok(())
}
