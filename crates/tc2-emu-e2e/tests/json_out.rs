//! tc2-hat-comms' json-out output: each classification made while recording written to the
//! UART as a line of JSON, whatever the species, for another device to act on. The capture
//! on the UART keeps the lines. See common/mod.rs for how classifications get to
//! tc2-hat-comms.
//!
//! Needs a freshly started emulator and the Cacophony API; run with `make e2e`.

mod common;

use common::{TIMEOUT, classify, set_up_comms, wait_for_classifier_labels, wait_for_comms_log};
use std::collections::BTreeMap;
use tc2_emu_e2e::{
    Capture, CommsOut, CommsSettings, Confidence, DeviceTrapSettings, JsonOutClassification,
    JsonOutMessage, LogSeq, PortalTrapSettings, Species, UartDevice, wait_for,
};

/// Waits for a json-out line after `since` and reads it, returning where it is in the log.
fn wait_for_message(what: &str, since: LogSeq) -> anyhow::Result<(LogSeq, JsonOutMessage)> {
    let line = wait_for(what, TIMEOUT, || Ok(Capture::lines(since)?.into_iter().next()))?;
    Ok((line.seq, line.json_out()?))
}

/// A classification as json-out writes it, for tc2-emu-track's predictions, which score
/// only the species they're for.
fn classification(species: Species, confidence: Confidence) -> JsonOutMessage {
    JsonOutMessage {
        kind: "classification".into(),
        data: JsonOutClassification {
            species: BTreeMap::from([(species, confidence)]),
            confidence,
        },
    }
}

/// Every classification is written as a line of JSON with its scores, whether or not the
/// trap settings name it as a species to trap or protect, and even with the trap turned off
/// on the portal, as json-out doesn't act on them.
#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn classifications_are_written_as_json_lines() -> anyhow::Result<()> {
    let portal = PortalTrapSettings::armed()
        .target(Species::Possum, Confidence::percent(80))
        .protect(Species::Kiwi, Confidence::percent(70))
        .disabled();
    let comms = set_up_comms(
        &portal,
        &DeviceTrapSettings::default(),
        UartDevice::Capture,
        CommsOut::JsonOut,
        Capture::mark,
    )?;
    wait_for_comms_log("json-out to start", comms.comms_started, "Running UART/json-out.")?;
    wait_for_classifier_labels()?;
    let mut mark = comms.prepared;

    for (species, confidence) in [
        (Species::Possum, Confidence::percent(90)),
        (Species::Kiwi, Confidence::percent(75)),
        (Species::Cat, Confidence::percent(40)),
        (Species::FalsePositive, Confidence::percent(99)),
    ] {
        classify(species, confidence)?;
        let (seq, message) = wait_for_message(&format!("the {species} classification"), mark)?;
        assert_eq!(message, classification(species, confidence));
        mark = seq;
    }
    let extra = Capture::lines(mark)?;
    assert!(extra.is_empty(), "more written than the classifications: {extra:?}");

    comms.device.managementd.set_comms(CommsSettings::off())?;
    Ok(())
}
