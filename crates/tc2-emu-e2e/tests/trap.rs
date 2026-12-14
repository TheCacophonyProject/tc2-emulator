//! The camera controlling a trap over the HAT's UART: tc2-hat-comms' trap-control
//! output, with the trap settings from the web portal, talking to the emulated trap
//! (tc2-emu-uart's trap, a model of spool-py) on the guest's /dev/serial0. See
//! common/mod.rs for how the settings and classifications get to tc2-hat-comms; the tests
//! set short durations on the device to test the timeouts.
//!
//! Needs a freshly started emulator and the Cacophony API; run with `make e2e`.

mod common;

use chrono::{DateTime, Utc};
use common::{
    CHECK_INTERVAL, DURATION, NO_CHANGE, SLACK, TIMEOUT, classify, set_portal_trap, set_up_comms,
    wait_for_classifier_labels, wait_for_event,
};
use std::thread::sleep;
use std::time::{Duration, Instant};
use tc2_emu_e2e::{
    CagePhase, CommsOut, CommsSettings, Confidence, DeviceTrapSettings, FaultsPatch, Guest,
    HistoryDir, LogDir, LogSeq, PortalTrapSettings, Species, SpoolConfig, SpoolState, TestDevice,
    Trap, TrapPageStatus, TrapStatus, UartDevice, wait_for,
};

/// Waits for a message after `since` that went `dir` (from the camera or to it) that
/// `matches`, and returns its place in the log, to look after next.
///
/// The log is read once per try, so the place returned is the message's own: taking a
/// mark and reading the messages separately would miss a message arriving in between,
/// leaving it after the mark as well as matched.
fn wait_for_message(
    what: &str,
    since: LogSeq,
    dir: LogDir,
    matches: impl Fn(&str) -> bool,
) -> anyhow::Result<LogSeq> {
    wait_for(what, TIMEOUT, || {
        Ok(Trap::log(since)?
            .into_iter()
            .filter(|entry| entry.dir == dir)
            .find(|entry| entry.text().is_some_and(|m| matches(&m)))
            .map(|entry| entry.seq))
    })
}

/// A request the trap got from the camera.
fn wait_for_request(
    what: &str,
    since: LogSeq,
    matches: impl Fn(&str) -> bool,
) -> anyhow::Result<LogSeq> {
    wait_for_message(what, since, LogDir::Received, matches)
}

/// A message the trap sent the camera.
fn wait_for_sent(
    what: &str,
    since: LogSeq,
    matches: impl Fn(&str) -> bool,
) -> anyhow::Result<LogSeq> {
    wait_for_message(what, since, LogDir::Sent, matches)
}

/// The ENABLE and DISABLE requests the trap got after `since`.
fn enable_requests(since: LogSeq) -> anyhow::Result<Vec<String>> {
    Ok(Trap::messages(since, LogDir::Received)?
        .into_iter()
        .filter(|m| m.starts_with("ENABLE") || m.starts_with("DISABLE"))
        .collect())
}

/// Waits for the trap page to have the trap's status, satisfying `check`, and returns it.
fn wait_for_status(
    device: &TestDevice,
    what: &str,
    check: impl Fn(&TrapStatus) -> bool,
) -> anyhow::Result<TrapStatus> {
    wait_for(what, TIMEOUT, || match device.managementd.trap_status()? {
        TrapPageStatus::Connected(status) => Ok(check(&status).then_some(status)),
        TrapPageStatus::Connecting { .. } => Ok(None),
    })
}

/// Whether the trap is armed.
fn armed(status: &TrapStatus) -> bool {
    status.state == SpoolState::Armed
}

/// Whether the trap is armed, with its cage empty.
fn armed_with_cage_idle(status: &TrapStatus) -> bool {
    armed(status) && status.cage_phase == Some(CagePhase::Idle)
}

/// Clears the trap's faults when a test ends, passed or not, so they don't carry over.
struct ClearFaults;

impl Drop for ClearFaults {
    fn drop(&mut self) {
        let _ = Trap::set_faults(&FaultsPatch::clear());
    }
}

struct Setup {
    device: TestDevice,
    /// The guest's clock when the test started, for its journal.
    start: DateTime<Utc>,
    /// The trap's log before tc2-hat-comms was turned on.
    before_comms: LogSeq,
    /// The trap's log after tc2-hat-comms set the trap to its default state.
    mark: LogSeq,
}

/// A new device with the portal's trap settings `portal`, and `[trap]` keys `device_trap`
/// set on the device (durations, `config` for the trap), with the trap plugged in. Turns on
/// tc2-hat-comms' trap-control, after `prepare` (e.g. faults), and waits for it to connect
/// to the trap and set it to its default state.
fn set_up(
    portal: PortalTrapSettings,
    device_trap: DeviceTrapSettings,
    prepare: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<Setup> {
    let comms =
        set_up_comms(&portal, &device_trap, UartDevice::Trap, CommsOut::TrapControl, || {
            prepare()?;
            Trap::mark()
        })?;
    let before_comms = comms.prepared;
    let connected =
        wait_for_request("tc2-hat-comms to connect to the trap", before_comms, |m| m == "PING")?;
    let startup = if portal.enabled_by_default() { "ENABLE 300" } else { "DISABLE" };
    let mark =
        wait_for_request(&format!("the trap to be set to {startup} at startup"), connected, |m| {
            m == startup
        })?;
    wait_for_classifier_labels()?;
    Ok(Setup { device: comms.device, start: comms.start, before_comms, mark })
}

/// Portal trap settings reach tc2-hat-comms through config sync and `[trap]`: the trap gets
/// its software and config.json; in safe mode a possum below its confidence, or a species
/// in neither list, changes nothing, a possum enables the trap and a kiwi disables it,
/// overriding the possum; the trap's messages and the camera's commands become events;
/// switched to armed, the trap is enabled and triggers on motion; turned off on the portal,
/// it's disabled and a possum doesn't enable it.
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn portal_trap_settings_control_the_trap() -> anyhow::Result<()> {
    // Safe by default: only enabled after a possum, and not after a kiwi.
    let portal = PortalTrapSettings::safe()
        .target(Species::Possum, Confidence::percent(80))
        .protect(Species::Kiwi, Confidence::percent(70));
    let config = SpoolConfig { cage_doors: Some(0), ..Default::default() };
    let device_trap = DeviceTrapSettings { config: config.clone(), ..Default::default() };
    let Setup { device, start, mark, .. } = set_up(portal, device_trap, || Ok(()))?;

    // The trap got its software and its config.json.
    let state = Trap::state(LogSeq::END)?;
    assert_eq!(state.config, Some(config));
    assert!(state.files.keys().any(|f| f.ends_with(".mpy")), "{:?}", state.files.keys());
    assert!(!state.status.camera_enabled, "{:?}", state.status);

    // Below the confidence needed, or not a species to trap: no change.
    classify(Species::Possum, Confidence::percent(70))?;
    classify(Species::Cat, Confidence::percent(99))?;
    sleep(NO_CHANGE);
    assert_eq!(enable_requests(mark)?, Vec::<String>::new());

    // A possum enables it, for 5 minutes at a time.
    classify(Species::Possum, Confidence::percent(90))?;
    let mark = wait_for_request("a possum to enable the trap", mark, |m| m == "ENABLE 300")?;
    let status = Trap::state(LogSeq::END)?.status;
    assert!(status.camera_enabled, "{status:?}");

    // A kiwi disables it, overriding the possum.
    classify(Species::Kiwi, Confidence::percent(75))?;
    let mark = wait_for_request("a kiwi to disable the trap", mark, |m| m == "DISABLE")?;
    classify(Species::Possum, Confidence::percent(95))?;
    sleep(NO_CHANGE);
    assert_eq!(enable_requests(mark)?, Vec::<String>::new(), "a possum just after a kiwi");

    // The trap reports being enabled and disabled, which become events, as do the
    // camera's commands.
    for kind in ["trapEnabled", "trapDisabled", "trapEnableCommand", "trapDisableCommand"] {
        wait_for_event(kind, start)?;
    }
    let comms = Guest::journal_since("tc2-hat-comms", start)?;
    assert!(comms.contains("Enabling trap, reason: Found an possum of confidence 90"), "{comms}");
    assert!(comms.contains("Disabling trap, reason: Found an kiwi of confidence 75"), "{comms}");

    // Armed by default: enabled once comms restarts with the new settings.
    let mark = Trap::mark()?;
    let armed_portal = PortalTrapSettings::armed()
        .target(Species::Possum, Confidence::percent(80))
        .protect(Species::Kiwi, Confidence::percent(70));
    set_portal_trap(&device, &armed_portal)?;
    let mark = wait_for_request("the trap to be enabled when armed", mark, |m| m == "ENABLE 300")?;

    // It triggers on motion.
    wait_for_status(&device, "the trap to be armed", armed)?;
    Trap::motion()?;
    wait_for_event("trapTriggered", start)?;

    // Turned off on the portal: disabled, and a possum doesn't enable it.
    let off =
        PortalTrapSettings::armed().target(Species::Possum, Confidence::percent(80)).disabled();
    set_portal_trap(&device, &off)?;
    let mark =
        wait_for_request("the trap to be disabled when turned off", mark, |m| m == "DISABLE")?;
    classify(Species::Possum, Confidence::percent(95))?;
    sleep(NO_CHANGE);
    assert_eq!(enable_requests(mark)?, Vec::<String>::new(), "a possum with the trap turned off");

    device.managementd.set_comms(CommsSettings::off())?;
    Ok(())
}

/// Armed mode with a protected species, with a 15s protect duration: a possum changes
/// nothing (already enabled), a kiwi disables the trap, a possum while the kiwi is
/// protected doesn't re-enable it, and the trap is enabled again once the protect duration
/// has passed. That comes up to 10s late, as tc2-hat-comms only re-checks every 10s when
/// nothing comes in.
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn armed_trap_is_disabled_by_a_protected_species_until_the_protect_duration_passes()
-> anyhow::Result<()> {
    let portal = PortalTrapSettings::armed()
        .target(Species::Possum, Confidence::percent(80))
        .protect(Species::Kiwi, Confidence::percent(70));
    let durations = DeviceTrapSettings {
        trap_duration: DURATION,
        protect_duration: DURATION,
        ..Default::default()
    };
    let Setup { device, mark, .. } = set_up(portal, durations, || Ok(()))?;

    // Already enabled, so a species to trap changes nothing.
    classify(Species::Possum, Confidence::percent(90))?;
    sleep(NO_CHANGE);
    assert_eq!(enable_requests(mark)?, Vec::<String>::new(), "a possum while armed");

    // A kiwi disables it, and a possum doesn't enable it while the kiwi is protected.
    classify(Species::Kiwi, Confidence::percent(75))?;
    let kiwi = Instant::now();
    let mark = wait_for_request("a kiwi to disable the armed trap", mark, |m| m == "DISABLE")?;
    classify(Species::Possum, Confidence::percent(95))?;
    sleep(NO_CHANGE);
    assert_eq!(enable_requests(mark)?, Vec::<String>::new(), "a possum while protecting a kiwi");

    // Enabled again once the protect duration has passed.
    wait_for_request("the trap to be enabled after the protect duration", mark, |m| {
        m == "ENABLE 300"
    })?;
    let protected = kiwi.elapsed();
    println!("Protected for {protected:?}");
    assert!(
        protected >= DURATION - SLACK,
        "enabled after {protected:?}, before the protect duration"
    );
    assert!(protected <= DURATION + CHECK_INTERVAL + SLACK, "enabled after {protected:?}");

    device.managementd.set_comms(CommsSettings::off())?;
    Ok(())
}

/// Safe mode with a target species, with 20s durations: a possum enables the trap; a second
/// possum 5s later keeps it enabled until 20s after the second one, then it's disabled; a
/// kiwi then blocks possums until its protect duration has passed, after which a possum
/// enables the trap again.
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn safe_trap_is_enabled_by_a_target_species_until_the_trap_duration_passes() -> anyhow::Result<()> {
    // Longer than DURATION, so that a second sighting can come well within it.
    let duration = Duration::from_secs(20);
    let portal = PortalTrapSettings::safe()
        .target(Species::Possum, Confidence::percent(80))
        .protect(Species::Kiwi, Confidence::percent(70));
    let durations = DeviceTrapSettings {
        trap_duration: duration,
        protect_duration: duration,
        ..Default::default()
    };
    let Setup { device, mark, .. } = set_up(portal, durations, || Ok(()))?;

    classify(Species::Possum, Confidence::percent(90))?;
    let first = Instant::now();
    let mark = wait_for_request("a possum to enable the safe trap", mark, |m| m == "ENABLE 300")?;

    // Another possum part way through keeps it enabled for the trap duration from then.
    sleep(Duration::from_secs(5));
    classify(Species::Possum, Confidence::percent(90))?;
    let second = Instant::now();
    assert_eq!(
        enable_requests(mark)?,
        Vec::<String>::new(),
        "disabled before the second possum was sent, {:?} after the first",
        first.elapsed()
    );
    let mark = wait_for_request("the trap to be disabled after the trap duration", mark, |m| {
        m == "DISABLE"
    })?;
    let (since_first, since_second) = (first.elapsed(), second.elapsed());
    println!("Enabled for {since_first:?}, {since_second:?} after the second possum");
    assert!(since_second >= duration - SLACK, "disabled {since_second:?} after the second possum");
    assert!(since_second <= duration + SLACK, "disabled {since_second:?} after the second possum");
    assert_eq!(enable_requests(mark)?, Vec::<String>::new());

    // A kiwi protects it from a possum for the protect duration.
    classify(Species::Kiwi, Confidence::percent(75))?;
    let kiwi = Instant::now();
    classify(Species::Possum, Confidence::percent(90))?;
    sleep(NO_CHANGE);
    assert_eq!(enable_requests(mark)?, Vec::<String>::new(), "a possum while protecting a kiwi");
    // Once the kiwi is no longer protected, a possum enables it.
    sleep((duration + Duration::from_secs(1)).saturating_sub(kiwi.elapsed()));
    classify(Species::Possum, Confidence::percent(90))?;
    wait_for_request("a possum to enable the trap after the protect duration", mark, |m| {
        m == "ENABLE 300"
    })?;

    device.managementd.set_comms(CommsSettings::off())?;
    Ok(())
}

/// The management interface's trap page: the status; cage commands refused without a cage;
/// opening a door puts the trap into manual mode, and stop stops it; both reach the trap
/// page's message history and become events; restart takes the trap out of manual mode,
/// but it stays disabled until tc2-hat-comms' next 1-minute enable renewal; and manual mode
/// left alone times out (manual_mode_timeout_minutes) and restarts the trap.
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn management_interface_controls_the_trap() -> anyhow::Result<()> {
    let portal = PortalTrapSettings::armed().target(Species::Possum, Confidence::percent(80));
    let config = SpoolConfig { manual_mode_timeout_minutes: Some(0.5), ..Default::default() };
    let config = DeviceTrapSettings { config, ..Default::default() };
    let Setup { device, start, .. } = set_up(portal, config, || Ok(()))?;
    let ui = &device.managementd;

    let status = wait_for_status(&device, "the trap to be armed", armed)?;
    assert!(status.camera_enabled, "{status:?}");
    assert_eq!(status.cage_phase, None, "{status:?}");

    // No cage fitted.
    let error = ui.trap_action("cage/hold").unwrap_err().to_string();
    assert!(error.contains("doesn't have a cage"), "{error}");

    // A door: manual mode, until restarted.
    let mark = Trap::mark()?;
    ui.trap_action("door/1/open")?;
    wait_for_sent("the door to open", mark, |m| m == "DOOR_OPENED 1")?;
    let status = ui.trap_status()?.connected()?;
    assert_eq!(
        (status.state, status.request.as_deref()),
        (SpoolState::Manual, Some("OPEN_DOOR_1")),
        "{status:?}"
    );
    ui.trap_action("stop")?;
    wait_for_sent("the trap to stop", mark, |m| m == "STOPPED")?;
    for kind in ["trapManualMode", "trapDoorOpened", "trapStopped"] {
        wait_for_event(kind, start)?;
    }

    // The page's history has them.
    let history = ui.trap_history()?;
    let has = |dir: HistoryDir, kind: &str| history.iter().any(|e| e.dir == dir && e.kind == kind);
    assert!(
        has(HistoryDir::Sent, "OPEN_DOOR_1")
            && has(HistoryDir::Received, "DOOR_OPENED")
            && has(HistoryDir::Received, "STOPPED"),
        "{history:?}"
    );

    // Restarting takes it out of manual mode. The trap forgets the camera's ENABLE when it
    // restarts, and tc2-hat-comms doesn't send another until its next renewal (each minute),
    // so the trap is disabled until then.
    let mark = Trap::mark()?;
    let restarted = Instant::now();
    ui.trap_action("restart")?;
    let status = wait_for_status(&device, "the trap to be armed after restarting", armed)?;
    assert!(!status.camera_enabled, "{status:?}");
    wait_for_request("the camera to enable the trap again", mark, |m| m == "ENABLE 300")?;
    println!("Disabled for {:?} after restarting", restarted.elapsed());

    // Left in manual mode, it restarts itself after manual_mode_timeout_minutes.
    let mark = Trap::mark()?;
    ui.trap_action("door/2/open")?;
    wait_for_sent("manual mode to time out", mark, |m| m == "MANUAL_MODE_TIMEOUT")?;
    wait_for_event("trapManualModeTimeout", start)?;
    wait_for_status(&device, "the trap to be armed after timing out", armed)?;

    ui.set_comms(CommsSettings::off())?;
    Ok(())
}

/// The holding cage (cage_doors 2, with 18s hold and exit waits): motion triggers the
/// spool into the cage, which waits for the animal to go in; cage commands sent in the
/// wrong phase are refused with spool-py's reason; once the animal is in, hold, kill and
/// killed finish the sequence and the trap is armed again; then with no command, the animal
/// is released when the hold runs out, and the cage finishes when the exit wait runs out.
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn cage_holds_the_animal_until_told_what_to_do() -> anyhow::Result<()> {
    let portal = PortalTrapSettings::armed().target(Species::Possum, Confidence::percent(80));
    // Holding and waiting for the animal to leave take 18s each, rather than a day.
    let config = SpoolConfig {
        cage_doors: Some(2),
        cage_hold_hours: Some(0.005),
        cage_exit_wait_hours: Some(0.005),
        ..Default::default()
    };
    let config = DeviceTrapSettings { config, ..Default::default() };
    let Setup { device, start, .. } = set_up(portal, config, || Ok(()))?;
    let ui = &device.managementd;
    wait_for_status(&device, "the trap to be armed", armed_with_cage_idle)?;

    // Triggered into the cage, waiting for the animal to go in.
    let mark = Trap::mark()?;
    Trap::motion()?;
    wait_for_sent("the trap to trigger", mark, |m| m == "TRIGGERED")?;
    let status = ui.trap_status()?.connected()?;
    assert_eq!(
        (status.state, status.cage_phase),
        (SpoolState::Cage, Some(CagePhase::WaitingForEntry)),
        "{status:?}"
    );
    let error = ui.trap_action("cage/hold").unwrap_err().to_string();
    assert!(
        error.contains("CAGE_HOLD can't be used while the cage is WAITING_FOR_ENTRY"),
        "{error}"
    );

    // Caught: held until told what to do.
    Trap::cage_entry()?;
    wait_for_sent("the animal to be held", mark, |m| m.starts_with("CAGE_CAPTURED"))?;
    assert_eq!(ui.trap_status()?.connected()?.cage_phase, Some(CagePhase::Holding));
    ui.trap_action("cage/hold")?;
    ui.trap_action("cage/kill")?;
    let status = ui.trap_status()?.connected()?;
    assert_eq!(status.cage_phase, Some(CagePhase::Exiting), "{status:?}");
    ui.trap_action("cage/killed")?;
    wait_for_sent("the cage to finish", mark, |m| {
        m == r#"CAGE_FINISHED {"Action":"KILL","Result":"KILLED"}"#
    })?;
    wait_for_status(&device, "the trap to be armed again", armed_with_cage_idle)?;

    // Nobody says what to do: released after the hold, and done after the wait.
    let mark = Trap::mark()?;
    Trap::motion()?;
    wait_for_sent("the trap to trigger again", mark, |m| m == "TRIGGERED")?;
    Trap::cage_entry()?;
    let held = Instant::now();
    wait_for_sent("the animal to be released", mark, |m| {
        m.starts_with(r#"CAGE_RELEASING {"Reason":"timeout""#)
    })?;
    let hold = Duration::from_secs(18);
    assert!(held.elapsed() >= hold - Duration::from_secs(1), "released after {:?}", held.elapsed());
    wait_for_sent("the cage to time out", mark, |m| {
        m == r#"CAGE_FINISHED {"Action":"RELEASE","Result":"TIMEOUT"}"#
    })?;
    assert!(
        held.elapsed() >= hold * 2 - Duration::from_secs(1),
        "finished after {:?}",
        held.elapsed()
    );

    for kind in [
        "trapCageCaptured",
        "trapCageHolding",
        "trapCageKilling",
        "trapCageReleasing",
        "trapCageFinished",
    ] {
        wait_for_event(kind, start)?;
    }
    ui.set_comms(CommsSettings::off())?;
    Ok(())
}

/// Recovery from a faulty trap: a reply dropped part way through uploading the software
/// to a new trap (tc2-hat-comms fails, restarts, clears out the half done upload and
/// uploads again); a corrupted reply (logged as lost in the history, then the next request
/// works); and a trap that doesn't answer (tc2-hat-comms keeps pinging, the trap page
/// refuses actions while it's still connecting, and it connects once the trap answers).
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn comms_recovers_from_a_faulty_trap() -> anyhow::Result<()> {
    let _clear = ClearFaults;
    let portal = PortalTrapSettings::armed().target(Species::Possum, Confidence::percent(80));
    // A new trap, so everything is uploaded, and a reply lost part way through the upload.
    let prepare = || {
        Trap::delete_files()?;
        Trap::set_faults(&FaultsPatch::drop("DECOMPRESS", 1))
    };
    let Setup { device, before_comms, .. } =
        set_up(portal, DeviceTrapSettings::default(), prepare)?;
    let ui = &device.managementd;

    // The upload failed, tc2-hat-comms restarted, cleared out the half done upload and
    // tried again.
    let received = Trap::messages(before_comms, LogDir::Received)?;
    assert!(received.iter().filter(|m| *m == "DELETE_TMP").count() >= 2, "{received:?}");
    let history = ui.trap_history()?;
    assert!(
        history.iter().any(|e| e.dir == HistoryDir::Failed && e.kind == "DECOMPRESS"),
        "{history:?}"
    );
    let files = Trap::state(LogSeq::END)?.files;
    assert!(files.len() > 10, "{:?}", files.keys());

    // A reply that can't be read: the request fails, and the next works.
    Trap::set_faults(&FaultsPatch::corrupt_replies(1))?;
    let _ = ui.trap_status();
    wait_for("a lost reply in the history", TIMEOUT, || {
        Ok(ui.trap_history()?.iter().any(|e| e.dir == HistoryDir::Lost).then_some(()))
    })?;
    wait_for_status(&device, "the trap's status after a lost reply", armed)?;

    // A trap that doesn't answer: tc2-hat-comms keeps trying, and connects once it does.
    Trap::set_faults(&FaultsPatch::silent(true))?;
    ui.set_comms(CommsSettings::off())?;
    sleep(Duration::from_secs(1));
    let mark = Trap::mark()?;
    ui.set_comms(CommsSettings::on(CommsOut::TrapControl))?;
    wait_for("tc2-hat-comms to be waiting for the trap", TIMEOUT, || {
        Ok(matches!(ui.trap_status()?, TrapPageStatus::Connecting { connection } if connection == "PINGING").then_some(()))
    })?;
    let error = ui.trap_action("stop").unwrap_err().to_string();
    assert!(error.contains("still connecting to the trap"), "{error}");
    Trap::set_faults(&FaultsPatch::silent(false))?;
    wait_for_request("the trap to be enabled once it answers", mark, |m| m == "ENABLE 300")?;
    wait_for_status(&device, "the trap's status once it answers", armed)?;

    ui.set_comms(CommsSettings::off())?;
    Ok(())
}
