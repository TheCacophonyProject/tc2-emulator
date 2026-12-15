//! What the device reports about itself to the cloud, through event-reporter: a service
//! that fails (service-watcher), the versions of the software it runs (version-reporter) and
//! its temperature and humidity (tc2-hat-temp, reading the HAT's AHT20, which it samples
//! every 5 seconds in the emulator).
//!
//! Like the trap events (see common/mod.rs), these are checked at event-reporter rather than
//! at the API: under `make e2e` the emulated clock is hours ahead of the host's, and the API
//! discards events more than 10 minutes in the future. What is checked is that the reporting
//! service noticed, and that event-reporter took the event.
//!
//! The RP2040's own log is read here too: on a camera tc2-rp2040-logs reads it over SWD into the
//! journal (the emulator's is the firmware's own log, carried by tc2-emu-logs; see the README), where a fault in the firmware
//! would show.
//!
//! Needs a freshly started emulator and the Cacophony API; run with `make e2e`.

mod common;

use common::{TIMEOUT, wait_for_event};
use std::time::Duration;
use tc2_emu_e2e::{Guest, Hardware, TestDevice, test_name, wait_for};

/// Waits for `unit`'s journal since `since` to contain `message`.
fn wait_for_journal(
    what: &str,
    unit: &str,
    since: chrono::DateTime<chrono::Utc>,
    message: &str,
    timeout: Duration,
) -> anyhow::Result<()> {
    wait_for(what, timeout, || {
        Ok(Guest::journal_since(unit, since)?.contains(message).then_some(()))
    })
}

/// A unit that fails is reported as a `systemError` event, whatever the unit: service-watcher
/// watches all of systemd. A transient unit of its own stands in for a Cacophony service, so
/// that nothing the device needs is stopped. (service-watcher reports each unit at most once
/// in 20 minutes, hence the unique name.)
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn a_failed_service_is_reported() -> anyhow::Result<()> {
    let _device = TestDevice::set_up()?;
    let unit = test_name("failing").replace('_', "-");
    let since = Guest::now()?;

    // Not run with `--wait`: systemd-run returns once it has started the unit. It logs and runs
    // a while before it fails, as a service does. One that fails at once, with nothing of its
    // own in the journal yet when service-watcher asks for its logs, makes service-watcher
    // exit ("unexpected end of JSON input": getLogs parses an empty journalctl output), and the
    // failure is never reported, as it only looks at changes after it restarts.
    Guest::run(&format!(
        "sudo systemd-run --unit={unit} sh -c 'echo {unit} is going wrong; sleep 5; exit 1'"
    ))?;
    let result = (|| {
        wait_for_journal(
            "service-watcher to see the failure",
            "service-watcher",
            since,
            &format!("Service failed. unitName: {unit}, activeState: failed"),
            TIMEOUT,
        )?;
        wait_for_event("systemError", since)
    })();
    // Leave no failed unit behind, whatever happened.
    let _ = Guest::run_any(&format!("sudo systemctl reset-failed {unit}.service"));
    result
}

/// version-reporter sends the packages installed as a `versionData` event, and asks for
/// events to be uploaded. It does this once at every boot, so it's run again here.
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn the_installed_versions_are_reported() -> anyhow::Result<()> {
    let _device = TestDevice::set_up()?;
    let since = Guest::now()?;

    Guest::run("sudo systemctl restart version-reporter")?;
    wait_for_journal(
        "version-reporter to add its event",
        "version-reporter",
        since,
        "Added versionData event, requesting upload of events.",
        TIMEOUT,
    )?;
    wait_for_event("versionData", since)?;
    // That it sent the packages the device has is up to dpkg-query; check that it has the
    // ones the camera's software comes in, which the event is for.
    let packages = Guest::run("dpkg-query --show --showformat '${Package}\\n'")?;
    for package in ["tc2-agent", "tc2-hat-controller", "event-reporter", "management-interface"] {
        assert!(packages.lines().any(|p| p == package), "{package} isn't installed:\n{packages}");
    }
    Ok(())
}

/// Puts the sensor's readings back however the test ends.
struct RestoreSensor;
impl Drop for RestoreSensor {
    fn drop(&mut self) {
        let _ = Hardware::set_aht20(Some(18.0), Some(60.0));
    }
}

/// tc2-hat-temp samples the AHT20 (every 5 seconds in the emulator, not a minute; see
/// guest-setup.sh) and reports a reading outside its limits (a
/// temperature over 50 or under -10, humidity over 70, and over 90 as too high) as its own
/// kind of event. The readings at the sensor are the emulated ones.
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn readings_outside_the_limits_are_reported() -> anyhow::Result<()> {
    let _device = TestDevice::set_up()?;
    let _restore = RestoreSensor;
    // The sample in progress, then the next one, which has to find the new reading.
    let sample = Duration::from_secs(5 + 5 + 20);

    for (temperature, humidity, logged, kind) in [
        (60.0, 60.0, "Temp too high!", "tempTooHigh"),
        (-20.0, 60.0, "Temp too low!", "tempTooLow"),
        (18.0, 80.0, "Humidity high", "humidityHigh"),
        (18.0, 95.0, "Humidity too high!", "humidityTooHigh"),
    ] {
        let since = Guest::now()?;
        Hardware::set_aht20(Some(temperature), Some(humidity))?;
        wait_for_journal(
            &format!("tc2-hat-temp to log \"{logged}\""),
            "tc2-hat-temp",
            since,
            logged,
            sample,
        )?;
        wait_for_journal(
            &format!("tc2-hat-temp to report {kind}"),
            "tc2-hat-temp",
            since,
            &format!("Reporting {kind}"),
            TIMEOUT,
        )?;
        wait_for_event(kind, since)?;
    }
    Ok(())
}

/// The RP2040's log is in the journal under tc2-rp2040-logs, with the priority of each line, as
/// on a camera. tc2-agent restarts the RP2040 whenever it starts, and the firmware logs that.
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn the_rp2040s_log_reaches_the_journal() -> anyhow::Result<()> {
    let _device = TestDevice::set_up()?;
    let since = Guest::now()?;

    Guest::run("sudo systemctl restart tc2-agent")?;
    wait_for_journal(
        "the firmware to log its restart",
        "tc2-rp2040-logs",
        since,
        "Restarted by tc2-agent",
        Duration::from_secs(60),
    )?;
    // It's an information line, so it's there at that priority and not among the warnings.
    let at = |priority: &str| {
        Guest::run(&format!(
            "journalctl -q -o cat -u tc2-rp2040-logs -p {priority} --since @{}",
            since.timestamp()
        ))
    };
    assert!(at("info")?.contains("Restarted by tc2-agent"));
    assert!(!at("warning")?.contains("Restarted by tc2-agent"), "logged as a warning");
    Ok(())
}
