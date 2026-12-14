//! tc2-hat-comms' at-esl output: classifications of target species, and battery readings,
//! sent with AT commands to a Celium ESL node (https://encounter.nz/the-celium-network/) on
//! the UART, which passes them on over its network. tc2-emu-uart's ESL node answers as
//! at-esl expects and keeps what it was sent; how faithful that is to a real node is only as
//! good as at-esl's own expectations (see tc2-emu-uart's src/esl/model.rs).
//!
//! at-esl acts on the classifier's post-processing of finished recordings (TrackingReprocessed
//! signals), not on classifications made while recording. It isn't a trap, so its species
//! are `[comms] target-species` (what Sidekick writes as `trap-species`, which managementd
//! keeps in `[comms]` for at-esl), not `[trap]`'s: the portal's trap here targets dogs, which
//! at-esl must ignore. After sending
//! one, it waits the minutes in the node's register 0x05 before sending another; battery
//! readings wait the hours and minutes in 0x12 and 0x13. It keeps when it last sent each in
//! /var/lib/tc2-hat-controller/at-esl-state.json, which the tests remove so each starts
//! afresh.
//!
//! See common/mod.rs for how the settings and classifications get to tc2-hat-comms.
//!
//! Needs a freshly started emulator and the Cacophony API; run with `make e2e`.

mod common;

use common::{
    NO_CHANGE, classify, classify_reprocessed, set_up_comms_with, wait_for_classifier_labels,
    wait_for_comms_log,
};
use std::collections::BTreeMap;
use std::thread::sleep;
use std::time::{Duration, Instant};
use tc2_emu_e2e::{
    CommsOut, CommsSettings, Confidence, DeviceTrapSettings, EslCommand, EslFaultsPatch, EslNode,
    EslRegister, Guest, Hardware, LogSeq, PortalTrapSettings, Scenes, Species, TestDevice,
    UartDevice, wait_for,
};

/// at-esl's lockout between classifications, as the tests set it in register 0x05: 1, the
/// least, in minutes. The image makes at-esl's lockout minutes 20 seconds long
/// (TC2_AT_ESL_MINUTE_SECONDS, see guest-setup.sh), so it's that long here.
const LOCKOUT: Duration = Duration::from_secs(20);

/// A new device running at-esl with `species` for it to send (none for any), the ESL node
/// plugged in with `registers` set and no faults, and at-esl's saved lockouts removed. Waits
/// for at-esl to start and the classifier to serve its labels. Returns the device and where
/// the node's log was when comms was turned on.
fn set_up(
    species: &[(Species, Confidence)],
    registers: &[(EslRegister, u8)],
) -> anyhow::Result<(TestDevice, LogSeq)> {
    let registers: BTreeMap<_, _> = registers.iter().copied().collect();
    let prepare = || {
        EslNode::set_faults(&EslFaultsPatch::clear())?;
        EslNode::set_registers(&registers)?;
        Guest::run("sudo rm -f /var/lib/tc2-hat-controller/at-esl-state.json")?;
        EslNode::mark()
    };
    // The trap's own species are different ones, which at-esl must not send.
    let portal = PortalTrapSettings::armed().target(Species::Dog, Confidence::percent(50));
    let settings =
        CommsSettings::on(CommsOut::AtEsl).with_species(species.iter().copied().collect());
    let comms = set_up_comms_with(
        &portal,
        &DeviceTrapSettings::default(),
        UartDevice::EslNode,
        settings,
        prepare,
    )?;
    let config = comms.device.managementd.comms_config()?;
    assert_eq!(config.target_species, species.iter().copied().collect(), "[comms] target-species");
    assert_eq!(
        comms.device.managementd.trap_config()?.target_species,
        portal.target,
        "[trap] target-species is the portal's, not at-esl's"
    );
    wait_for_comms_log("at-esl to start", comms.comms_started, "Running AT-ESL output.")?;
    wait_for_classifier_labels()?;
    Ok((comms.device, comms.prepared))
}

/// Waits for the node to get a command after `since` that `matches`, and returns where it
/// is in the log.
fn wait_for_command(
    what: &str,
    since: LogSeq,
    timeout: Duration,
    matches: impl Fn(&EslCommand) -> bool,
) -> anyhow::Result<LogSeq> {
    wait_for(what, timeout, || {
        Ok(EslNode::commands(since)?
            .into_iter()
            .find(|(_, command)| matches(command))
            .map(|(seq, _)| seq))
    })
}

/// Waits for the node to get `species` classified with `confidence`.
fn wait_for_classification(
    since: LogSeq,
    species: Species,
    confidence: Confidence,
) -> anyhow::Result<LogSeq> {
    let expected = EslCommand::Classification { label: species, confidence };
    wait_for_command(
        &format!("the node to get {species} {confidence}"),
        since,
        common::TIMEOUT,
        |c| *c == expected,
    )
}

/// Checks the node gets no classifications after `since` for a while.
fn assert_no_classifications(what: &str, since: LogSeq) -> anyhow::Result<()> {
    sleep(NO_CHANGE);
    assert_eq!(EslNode::classifications(since)?, [], "{what}");
    Ok(())
}

/// With a target species: classifications from post-processing of the target species at or
/// above its confidence are sent to the node (woken first), and nothing else is (another
/// species, a possum below its confidence, or a classification made while recording); after
/// each, at-esl reads the node's lockout (register 0x05, 1 minute) and sends nothing more
/// until it has passed.
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn target_species_are_sent_to_the_node_once_per_lockout() -> anyhow::Result<()> {
    let (device, mark) = set_up(
        &[(Species::Possum, Confidence::percent(80))],
        &[(EslRegister::PREDICTION_LOCKOUT_MINUTES, 1)],
    )?;

    classify_reprocessed(Species::Cat, Confidence::percent(99))?;
    classify_reprocessed(Species::Possum, Confidence::percent(70))?;
    classify(Species::Possum, Confidence::percent(99))?;
    assert_no_classifications(
        "a cat, a possum below its confidence, or one made while recording",
        mark,
    )?;

    classify_reprocessed(Species::Possum, Confidence::percent(90))?;
    let sent = wait_for_classification(mark, Species::Possum, Confidence::percent(90))?;
    let first = Instant::now();
    let commands: Vec<_> =
        EslNode::commands(mark)?.into_iter().map(|(_, command)| command).collect();
    let possum =
        commands.iter().position(|c| matches!(c, EslCommand::Classification { .. })).unwrap();
    assert_eq!(commands.get(possum.wrapping_sub(1)), Some(&EslCommand::Wake), "{commands:?}");
    wait_for_command("at-esl to read the lockout", sent, common::TIMEOUT, |c| {
        *c == EslCommand::RegisterDump { row: 0x00 }
    })?;

    classify_reprocessed(Species::Possum, Confidence::percent(95))?;
    assert_no_classifications("a possum within the lockout", sent)?;

    sleep(LOCKOUT.saturating_sub(first.elapsed()) + Duration::from_secs(1));
    classify_reprocessed(Species::Possum, Confidence::percent(92))?;
    wait_for_classification(sent, Species::Possum, Confidence::percent(92))?;

    device.managementd.set_comms(CommsSettings::off())?;
    Ok(())
}

/// With no target species, at-esl sends any classification at 50% or more other than a
/// false positive.
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn without_target_species_any_confident_classification_but_a_false_positive_is_sent()
-> anyhow::Result<()> {
    let (device, mark) = set_up(&[], &[(EslRegister::PREDICTION_LOCKOUT_MINUTES, 1)])?;

    classify_reprocessed(Species::FalsePositive, Confidence::percent(99))?;
    classify_reprocessed(Species::Cat, Confidence::percent(40))?;
    assert_no_classifications("a false positive, or a cat below 50%", mark)?;

    classify_reprocessed(Species::Cat, Confidence::percent(60))?;
    wait_for_classification(mark, Species::Cat, Confidence::percent(60))?;

    device.managementd.set_comms(CommsSettings::off())?;
    Ok(())
}

/// The emulated main battery's voltage, which the tests put back.
const BATTERY_VOLTS: f32 = 12.0;

/// Puts the emulated battery back to [`BATTERY_VOLTS`] when a test ends, passed or not.
struct RestoreBattery;

impl Drop for RestoreBattery {
    fn drop(&mut self) {
        let _ = Hardware::set_hv_battery_volts(BATTERY_VOLTS);
    }
}

/// tc2-hat-attiny reads the battery every 2 minutes, but only signals a reading when the
/// charge has changed by 5% or more since the last one it signalled (or the chemistry it
/// detects changes), so a steady battery sends nothing after the first reading. When the
/// emulated battery drops from 12V (about 90%) to 11.4V, the next reading reaches the node
/// in hundredths of a volt, and at-esl then reads its reading interval from the node
/// (registers 0x12 and 0x13, set to 2 minutes here).
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn a_change_in_battery_charge_is_sent_to_the_node() -> anyhow::Result<()> {
    let _restore = RestoreBattery;
    let registers =
        [(EslRegister::READING_INTERVAL_HOURS, 0), (EslRegister::READING_INTERVAL_MINUTES, 2)];
    let since = Guest::now()?;
    let (device, mark) = set_up(&[], &registers)?;

    Hardware::set_hv_battery_volts(11.4)?;
    let sent = wait_for_command("a battery reading", mark, Duration::from_secs(150), |c| {
        matches!(c, EslCommand::Battery { .. })
    })?;
    let readings: Vec<_> = EslNode::commands(mark)?
        .into_iter()
        .filter_map(|(_, command)| match command {
            EslCommand::Battery { centivolts } => Some(centivolts),
            _ => None,
        })
        .collect();
    assert!(matches!(readings.as_slice(), [1130..=1150]), "{readings:?}");
    wait_for_command("at-esl to read the reading interval", sent, common::TIMEOUT, |c| {
        *c == EslCommand::RegisterDump { row: 0x10 }
    })?;
    wait_for_comms_log(
        "at-esl to take the interval from the node",
        since,
        "Battery lockout time = 2 (mins)",
    )?;

    device.managementd.set_comms(CommsSettings::off())?;
    Ok(())
}

/// A node that answers a classification with `E^RROR`: at-esl logs the error and carries
/// on, and sends the next classification once the lockout has passed.
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn a_node_error_is_logged_and_later_classifications_are_still_sent() -> anyhow::Result<()> {
    let since = Guest::now()?;
    let (device, mark) = set_up(
        &[(Species::Possum, Confidence::percent(80))],
        &[(EslRegister::PREDICTION_LOCKOUT_MINUTES, 1)],
    )?;

    EslNode::set_faults(&EslFaultsPatch::error_replies(1))?;
    classify_reprocessed(Species::Possum, Confidence::percent(90))?;
    let failed = Instant::now();
    wait_for_comms_log("at-esl to log the node's error", since, "device returned ERROR")?;
    let state = EslNode::state(mark)?;
    assert!(state.log.iter().any(|entry| entry.error.is_some()), "{:?}", state.log);

    sleep(LOCKOUT.saturating_sub(failed.elapsed()) + Duration::from_secs(1));
    classify_reprocessed(Species::Possum, Confidence::percent(91))?;
    wait_for_classification(mark, Species::Possum, Confidence::percent(91))?;

    device.managementd.set_comms(CommsSettings::off())?;
    Ok(())
}

/// The whole way from a recording: in high power with an always-on window, the emulated
/// Lepton sees a cat, thermal-recorder records it, the classifier post-processes the
/// recording, and at-esl sends the cat to the node.
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn a_recorded_cat_reaches_the_node_after_post_processing() -> anyhow::Result<()> {
    let (device, mark) = set_up(
        &[(Species::Cat, Confidence::percent(50))],
        &[(EslRegister::PREDICTION_LOCKOUT_MINUTES, 1)],
    )?;
    device.managementd.set_always_on()?;
    // thermal-recorder restarts for the window change; give it time to run with frames.
    sleep(Duration::from_secs(45));

    Scenes::play("cat-trigger")?;
    wait_for_command("the recorded cat to reach the node", mark, Duration::from_secs(420), |c| {
        matches!(c, EslCommand::Classification { label: Species::Cat, .. })
    })?;
    println!("Sent to the node: {:?}", EslNode::classifications(mark)?);

    wait_for("the scene to end", Duration::from_secs(120), || {
        Ok(Scenes::status().is_ok_and(|status| status == "hold").then_some(()))
    })?;
    device.managementd.set_comms(CommsSettings::off())?;
    Ok(())
}
