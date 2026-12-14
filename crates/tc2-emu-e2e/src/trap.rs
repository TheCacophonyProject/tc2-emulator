//! The emulated trap on the HAT's UART (tc2-emu-uart's `/trap`), what managementd's
//! trap page reports about it, and the trap settings on the portal and the device.
//!
//! The responses are deserialized into types, so a missing or malformed field fails the
//! request that read it, with the body, rather than reading as `null` and failing (or
//! passing) a comparison later.

use crate::{LogSeq, now_iso, send_json, uart_url};
use chrono::{DateTime, Utc};
use reqwest::blocking::Client;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

/// Which way a message in the emulated trap's log went.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogDir {
    /// From the camera.
    Received,
    /// To the camera.
    Sent,
    /// A line that didn't parse, or that the trap ignored (restarting, silent, or a fault).
    Dropped,
}

/// A message in the emulated trap's log.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogEntry {
    pub seq: LogSeq,
    pub time: DateTime<Utc>,
    pub dir: LogDir,
    /// The request's id, which its response carries too; 0 for a message the trap sent on
    /// its own. None for a line that didn't parse.
    pub id: Option<u32>,
    /// The message's type, such as `ENABLE`. None for a line that didn't parse.
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub payload: Option<String>,
    /// The line as it came, for a dropped one.
    pub line: Option<String>,
}

impl LogEntry {
    /// The message as `TYPE` or `TYPE payload`, or None for a line that didn't parse.
    pub fn text(&self) -> Option<String> {
        let kind = self.kind.as_deref()?;
        Some(match self.payload.as_deref() {
            None | Some("") => kind.to_string(),
            Some(payload) => format!("{kind} {payload}"),
        })
    }
}

/// Where the trap is in spool-py's sequence (its status's `State`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SpoolState {
    Resetting,
    Armed,
    Triggered,
    DryTriggered,
    Cage,
    Manual,
}

/// Where a trap with a holding cage is with an animal (its status's `CagePhase`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CagePhase {
    Idle,
    WaitingForEntry,
    Holding,
    Exiting,
    Manual,
}

/// The trap's status, as it answers `STATUS` and sends in `STATUS_CHANGED` (spool-py's).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct TrapStatus {
    pub state: SpoolState,
    /// While armed: whether the trap will trigger, as the camera enabled it and its own
    /// checks allow.
    pub enabled: Option<bool>,
    /// While armed and not enabled: why.
    pub disabled_reason: Option<String>,
    /// The manual request in progress, such as `OPEN_DOOR_1`.
    pub request: Option<String>,
    /// None without a cage.
    pub cage_phase: Option<CagePhase>,
    #[serde(default)]
    pub observation_mode: bool,
    /// Whether the camera's last `ENABLE` is still in force.
    pub camera_enabled: bool,
}

/// What managementd's trap page reports: the trap's status, or how far tc2-hat-comms has
/// got connecting to it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum TrapPageStatus {
    Connecting {
        /// The stage, such as `PINGING`.
        #[serde(rename = "Connection")]
        connection: String,
    },
    Connected(TrapStatus),
}

impl TrapPageStatus {
    /// The trap's status, or an error while tc2-hat-comms is still connecting.
    pub fn connected(self) -> anyhow::Result<TrapStatus> {
        match self {
            TrapPageStatus::Connected(status) => Ok(status),
            TrapPageStatus::Connecting { connection } => {
                anyhow::bail!("still connecting to the trap: {connection}")
            }
        }
    }
}

/// Which way a message in the trap page's history went (tc2-hat-comms' TrapHistoryEntry).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryDir {
    /// To the trap.
    Sent,
    /// From the trap.
    Received,
    /// Sent, and got no response: the payload is the error.
    Failed,
    /// A line from the trap that couldn't be read: the payload is the error.
    Lost,
}

/// A message in the trap page's history.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryEntry {
    pub time: DateTime<Utc>,
    pub dir: HistoryDir,
    /// Matches a response to its request; 0 (left out) for one the trap sent on its own.
    #[serde(default)]
    pub id: i64,
    /// Empty for a lost line.
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub payload: String,
}

/// spool-py's settings the emulated trap is running with, from the `config.json` the camera
/// uploaded, with spool-py's defaults.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunningConfig {
    pub observation_mode: bool,
    pub spool_reset_delay_minutes: f64,
    pub manual_mode_timeout_minutes: f64,
    pub motion_message_gap: f64,
    pub cage_doors: u64,
    pub cage_entry_timeout_minutes: f64,
    pub cage_hold_hours: f64,
    pub cage_exit_wait_hours: f64,
}

/// Faults to give the emulated trap (see [`Trap::set_faults`]). Those left as None are
/// left as they are.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct FaultsPatch {
    /// Answers nothing, as if unplugged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub silent: Option<bool>,
    /// How many more requests of each type to ignore, as lost lines.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drop: Option<BTreeMap<String, u32>>,
    /// How many more replies to send with a bad checksum.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corrupt_replies: Option<u32>,
}

impl FaultsPatch {
    /// No faults at all.
    pub fn clear() -> Self {
        FaultsPatch { silent: Some(false), drop: Some(BTreeMap::new()), corrupt_replies: Some(0) }
    }

    /// Answering nothing, as if unplugged, or answering again.
    pub fn silent(silent: bool) -> Self {
        FaultsPatch { silent: Some(silent), ..Default::default() }
    }

    /// Ignoring the next `count` requests of type `kind`, as lost lines.
    pub fn drop(kind: &str, count: u32) -> Self {
        FaultsPatch {
            drop: Some(BTreeMap::from([(kind.to_string(), count)])),
            ..Default::default()
        }
    }

    /// Sending the next `count` replies with a bad checksum.
    pub fn corrupt_replies(count: u32) -> Self {
        FaultsPatch { corrupt_replies: Some(count), ..Default::default() }
    }
}

/// The faults the emulated trap has been given (see [`Trap::set_faults`]).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Faults {
    /// Answers nothing, as if unplugged.
    pub silent: bool,
    /// How many more requests of each type to ignore, as lost lines.
    pub drop: BTreeMap<String, u32>,
    /// How many more replies to send with a bad checksum.
    pub corrupt_replies: u32,
}

/// A file on the emulated trap.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrapFile {
    pub size: u64,
    /// As `LS` reports it.
    pub hash: String,
}

/// The emulated trap's state (`GET /state`).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrapState {
    pub status: TrapStatus,
    /// How long the camera's last `ENABLE` has left, if it's in force.
    pub camera_enabled_for_secs: Option<u64>,
    pub restarting: bool,
    pub restarts: u32,
    /// The trap's clock, as the camera set it (or the host's until then).
    pub clock: DateTime<Utc>,
    pub clock_set: bool,
    pub running_config: RunningConfig,
    pub faults: Faults,
    pub files: BTreeMap<String, TrapFile>,
    /// The committed `config.json`, as the camera wrote it. None if there isn't one; an
    /// error to read the state if it isn't spool-py's config.
    pub config: Option<SpoolConfig>,
    /// The messages after the `since` it was read with.
    pub log: Vec<LogEntry>,
}

/// The trap's part of tc2-emu-uart's control API.
fn trap_url() -> String {
    format!("{}/trap", uart_url())
}

/// The emulated trap on the HAT's UART (tc2-emu-uart's `/trap`): what tc2-hat-comms
/// sent it, and things happening at the trap.
pub struct Trap;

impl Trap {
    /// Its status, files, committed `config.json`, settings, and the messages after `since`.
    pub fn state(since: LogSeq) -> anyhow::Result<TrapState> {
        send_json(Client::new().get(format!("{}/state", trap_url())).query(&[("since", since)]))
    }

    /// Where the log is up to, to read only the messages after this.
    pub fn mark() -> anyhow::Result<LogSeq> {
        Ok(Self::state(LogSeq::START)?.log.last().map_or(LogSeq::START, |entry| entry.seq))
    }

    /// The messages after `since` that went `dir`, as `TYPE` or `TYPE payload`.
    pub fn messages(since: LogSeq, dir: LogDir) -> anyhow::Result<Vec<String>> {
        Ok(Self::log(since)?
            .iter()
            .filter(|entry| entry.dir == dir)
            .filter_map(LogEntry::text)
            .collect())
    }

    /// The messages after `since`, as logged.
    pub fn log(since: LogSeq) -> anyhow::Result<Vec<LogEntry>> {
        Ok(Self::state(since)?.log)
    }

    /// The external PIR in the cage sees an animal go in, once the spool has triggered
    /// with a cage fitted.
    pub fn cage_entry() -> anyhow::Result<()> {
        send_json::<Value>(Client::new().post(format!("{}/cage/entry", trap_url())))?;
        Ok(())
    }

    /// Sets the faults `faults` has, leaving the rest as they are.
    pub fn set_faults(faults: &FaultsPatch) -> anyhow::Result<()> {
        send_json::<Value>(Client::new().patch(format!("{}/faults", trap_url())).json(faults))?;
        Ok(())
    }

    /// Wipes the trap's files, so tc2-hat-comms uploads everything again.
    pub fn delete_files() -> anyhow::Result<()> {
        send_json::<Value>(Client::new().delete(format!("{}/files", trap_url())))?;
        Ok(())
    }

    /// PIR motion at the trap.
    pub fn motion() -> anyhow::Result<()> {
        send_json::<Value>(Client::new().post(format!("{}/motion", trap_url())))?;
        Ok(())
    }

    /// The trap sends a message of its own, such as `SPOOL_RESET_FAILED`.
    pub fn send_event(kind: &str, payload: &str) -> anyhow::Result<()> {
        send_json::<Value>(
            Client::new()
                .post(format!("{}/event", trap_url()))
                .json(&json!({ "type": kind, "payload": payload })),
        )?;
        Ok(())
    }
}

/// A species the classifier can name, written as its label: the `labels` of the classifier's
/// model (the JSON in `model.tar` from the latest `pi-vX.x` release of
/// <https://github.com/TheCacophonyProject/AI-Model/releases>; these are pi-v1.1's). They're
/// also tc2-hat-comms' default labels, less `chicken` and `weka`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Species {
    Bird,
    Cat,
    Chicken,
    Deer,
    Dog,
    FalsePositive,
    Hedgehog,
    Human,
    Kiwi,
    Leporidae,
    Mustelid,
    Penguin,
    Possum,
    Rodent,
    Sheep,
    Vehicle,
    Wallaby,
    Weka,
}

impl Species {
    pub const ALL: [Species; 18] = [
        Species::Bird,
        Species::Cat,
        Species::Chicken,
        Species::Deer,
        Species::Dog,
        Species::FalsePositive,
        Species::Hedgehog,
        Species::Human,
        Species::Kiwi,
        Species::Leporidae,
        Species::Mustelid,
        Species::Penguin,
        Species::Possum,
        Species::Rodent,
        Species::Sheep,
        Species::Vehicle,
        Species::Wallaby,
        Species::Weka,
    ];

    /// The classifier's label for it, as in its predictions and the trap settings.
    pub fn label(self) -> &'static str {
        match self {
            Species::Bird => "bird",
            Species::Cat => "cat",
            Species::Chicken => "chicken",
            Species::Deer => "deer",
            Species::Dog => "dog",
            Species::FalsePositive => "false-positive",
            Species::Hedgehog => "hedgehog",
            Species::Human => "human",
            Species::Kiwi => "kiwi",
            Species::Leporidae => "leporidae",
            Species::Mustelid => "mustelid",
            Species::Penguin => "penguin",
            Species::Possum => "possum",
            Species::Rodent => "rodent",
            Species::Sheep => "sheep",
            Species::Vehicle => "vehicle",
            Species::Wallaby => "wallaby",
            Species::Weka => "weka",
        }
    }
}

impl std::fmt::Display for Species {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// How sure the classifier is of a species, as a percentage: in a prediction, or as the
/// least a classification needs for the trap settings to act on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct Confidence(u8);

impl Confidence {
    /// `percent`%. Panics if it's over 100: at compile time where it's a constant.
    pub const fn percent(percent: u8) -> Self {
        assert!(percent <= 100, "a confidence is a percentage, 0 to 100");
        Confidence(percent)
    }

    pub fn as_percent(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for Confidence {
    type Error = String;

    fn try_from(percent: u8) -> Result<Self, Self::Error> {
        if percent <= 100 {
            Ok(Confidence(percent))
        } else {
            Err(format!("a confidence of {percent}%"))
        }
    }
}

impl From<Confidence> for u8 {
    fn from(confidence: Confidence) -> u8 {
        confidence.0
    }
}

impl std::fmt::Display for Confidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}%", self.0)
    }
}

/// Species, each with the confidence a classification of it needs to count.
pub type SpeciesConfidences = BTreeMap<Species, Confidence>;

/// What a trap does when no species to trap or protect have been seen recently.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrapDefaultState {
    /// Triggers on any movement, unless a species to protect has been seen recently. An
    /// empty `DefaultState` on the device means this.
    #[serde(alias = "")]
    Armed,
    /// Triggers only while a species to trap has been seen recently, and no species to
    /// protect.
    Safe,
}

/// A device's trap settings on the portal (its settings' `trap` section), as the web
/// portal sets them. Built from [`PortalTrapSettings::armed`] or
/// [`PortalTrapSettings::safe`]:
///
/// ```ignore
/// PortalTrapSettings::armed()
///     .target(Species::Possum, Confidence::percent(80))
///     .protect(Species::Kiwi, Confidence::percent(70))
/// ```
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortalTrapSettings {
    pub enabled: bool,
    pub default_state: TrapDefaultState,
    pub target: SpeciesConfidences,
    pub protect: SpeciesConfidences,
    /// When they were changed, as the portal stamps them (see [`now_iso`]).
    pub updated: String,
}

impl PortalTrapSettings {
    /// Turned on and armed, with no species yet, changed now.
    pub fn armed() -> Self {
        Self::with_default_state(TrapDefaultState::Armed)
    }

    /// Turned on and safe, with no species yet, changed now.
    pub fn safe() -> Self {
        Self::with_default_state(TrapDefaultState::Safe)
    }

    fn with_default_state(default_state: TrapDefaultState) -> Self {
        PortalTrapSettings {
            enabled: true,
            default_state,
            target: SpeciesConfidences::new(),
            protect: SpeciesConfidences::new(),
            updated: now_iso(),
        }
    }

    /// Also traps `species`, classified with at least `confidence`.
    pub fn target(mut self, species: Species, confidence: Confidence) -> Self {
        self.target.insert(species, confidence);
        self
    }

    /// Also protects `species`, classified with at least `confidence`.
    pub fn protect(mut self, species: Species, confidence: Confidence) -> Self {
        self.protect.insert(species, confidence);
        self
    }

    /// Turned off: classifications aren't acted on.
    pub fn disabled(mut self) -> Self {
        self.enabled = false;
        self
    }

    /// Whether the trap is enabled when no species have been seen recently.
    pub fn enabled_by_default(&self) -> bool {
        self.enabled && self.default_state == TrapDefaultState::Armed
    }
}

/// Which of tc2-hat-comms' outputs runs (`[comms] comms-out`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CommsOut {
    /// Controls a trap over the UART.
    TrapControl,
    /// The same as [`CommsOut::TrapControl`], under the name Sidekick writes.
    Uart,
    /// A high or low level on the UART's TX pin (GPIO14) for whether the trap should be
    /// active, for a relay.
    Simple,
    /// Each classification as a JSON line on the UART.
    JsonOut,
    /// Classifications (of target species) and battery readings to a Celium ESL node.
    AtEsl,
}

/// The device's `[comms]` keys, as Sidekick writes them with [`crate::Managementd::set_comms`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct CommsSettings {
    pub enable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comms_out: Option<CommsOut>,
    /// The species at-esl sends, as Sidekick writes them: `trap-species`, which managementd
    /// keeps in `[comms]` as `target-species` while the output is at-esl (and moves to
    /// `[trap]` for the others).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trap_species: Option<SpeciesConfidences>,
}

impl CommsSettings {
    /// Comms off, leaving the output as it is.
    pub fn off() -> Self {
        CommsSettings { enable: false, comms_out: None, trap_species: None }
    }

    /// Comms on, running `output`.
    pub fn on(output: CommsOut) -> Self {
        CommsSettings { enable: true, comms_out: Some(output), trap_species: None }
    }

    /// Also sets the species `at-esl` sends (`trap-species`, as Sidekick calls them).
    pub fn with_species(mut self, species: SpeciesConfidences) -> Self {
        self.trap_species = Some(species);
        self
    }
}

/// The device's `[comms]` as managementd's `/api/config` returns it: go-config's Comms, with
/// the trap settings Sidekick still reads there filled in from `[trap]`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct CommsConfig {
    pub enable: bool,
    /// None when it was never set.
    #[serde(deserialize_with = "empty_as_none")]
    pub comms_out: Option<CommsOut>,
    pub bluetooth: bool,
    pub power_output: String,
    #[serde(deserialize_with = "go_nanoseconds")]
    pub power_up_duration: Duration,
    /// at-esl's species: `[comms] target-species`.
    #[serde(deserialize_with = "null_as_empty")]
    pub target_species: SpeciesConfidences,
    /// When the section was last changed; None when it never was.
    pub updated: Option<DateTime<Utc>>,
    pub trap_enabled_by_default: bool,
    #[serde(deserialize_with = "null_as_empty")]
    pub trap_species: SpeciesConfidences,
    #[serde(deserialize_with = "go_nanoseconds")]
    pub trap_duration: Duration,
    #[serde(deserialize_with = "null_as_empty")]
    pub protect_species: SpeciesConfidences,
    #[serde(deserialize_with = "go_nanoseconds")]
    pub protect_duration: Duration,
}

/// What Sidekick's AI control page writes to `[comms]`, which still includes the trap
/// settings that go-config v1.37.0 moved to `[trap]` (managementd moves them there).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct LegacySidekickComms {
    pub enable: bool,
    pub comms_out: CommsOut,
    pub trap_enabled_by_default: bool,
    pub trap_species: SpeciesConfidences,
    #[serde(serialize_with = "go_duration")]
    pub trap_duration: Duration,
    /// Sidekick sends `null` for none.
    pub protect_species: Option<SpeciesConfidences>,
    #[serde(serialize_with = "go_duration")]
    pub protect_duration: Duration,
}

/// spool-py's settings, as the camera sends them to the trap in its `config.json` (from the
/// device's `[trap]` `config`). Those left as None take spool-py's defaults.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpoolConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observation_mode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spool_reset_delay_minutes: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manual_mode_timeout_minutes: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub motion_message_gap: Option<f64>,
    /// 0 without a holding cage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cage_doors: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cage_entry_timeout_minutes: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cage_hold_hours: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cage_exit_wait_hours: Option<f64>,
}

/// The keys of the device's `[trap]` that are set on the device rather than the portal,
/// as written with [`crate::Managementd::set_config`].
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub struct DeviceTrapSettings {
    /// How long the trap stays enabled after a species to trap.
    #[serde(serialize_with = "go_duration")]
    pub trap_duration: Duration,
    /// How long the trap stays disabled after a species to protect.
    #[serde(serialize_with = "go_duration")]
    pub protect_duration: Duration,
    pub config: SpoolConfig,
}

impl Default for DeviceTrapSettings {
    /// go-config's defaults.
    fn default() -> Self {
        DeviceTrapSettings {
            trap_duration: Duration::from_secs(60),
            protect_duration: Duration::from_secs(60),
            config: SpoolConfig::default(),
        }
    }
}

/// The device's `[trap]`, as managementd's `/api/config` returns it (go-config's Trap).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields)]
pub struct TrapConfig {
    pub enabled: bool,
    pub default_state: TrapDefaultState,
    #[serde(deserialize_with = "null_as_empty")]
    pub target_species: SpeciesConfidences,
    #[serde(deserialize_with = "null_as_empty")]
    pub protect_species: SpeciesConfidences,
    #[serde(deserialize_with = "go_nanoseconds")]
    pub trap_duration: Duration,
    #[serde(deserialize_with = "go_nanoseconds")]
    pub protect_duration: Duration,
    /// None when it was never set.
    pub config: Option<SpoolConfig>,
    pub updated: Option<DateTime<Utc>>,
}

/// A duration as Go's `time.ParseDuration` reads it, as config.toml has them.
fn go_duration<S: Serializer>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error> {
    let text = if duration.subsec_nanos() == 0 {
        format!("{}s", duration.as_secs())
    } else {
        format!("{}ns", duration.as_nanos())
    };
    serializer.serialize_str(&text)
}

/// A Go `time.Duration` as encoding/json writes it: nanoseconds.
fn go_nanoseconds<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
    Ok(Duration::from_nanos(u64::deserialize(deserializer)?))
}

/// An enum that Go leaves as an empty string when it isn't set.
fn empty_as_none<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<CommsOut>, D::Error> {
    match String::deserialize(deserializer)?.as_str() {
        "" => Ok(None),
        value => CommsOut::deserialize(serde::de::value::StrDeserializer::new(value)).map(Some),
    }
}

/// A Go map, which encoding/json writes as `null` when it's nil.
fn null_as_empty<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<SpeciesConfidences, D::Error> {
    Ok(Option::<SpeciesConfidences>::deserialize(deserializer)?.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn species_are_written_as_their_labels() {
        for species in Species::ALL {
            assert_eq!(serde_json::to_value(species).unwrap(), json!(species.label()));
            assert_eq!(serde_json::from_value::<Species>(json!(species.label())).unwrap(), species);
        }
    }

    #[test]
    fn confidences_are_percentages() {
        assert_eq!(
            serde_json::from_value::<Confidence>(json!(80)).unwrap(),
            Confidence::percent(80)
        );
        assert!(serde_json::from_value::<Confidence>(json!(101)).is_err());
        assert_eq!(serde_json::to_value(Confidence::percent(80)).unwrap(), json!(80));
    }

    #[test]
    fn portal_settings_are_written_as_the_portal_does() {
        let settings = PortalTrapSettings::safe()
            .target(Species::Possum, Confidence::percent(80))
            .protect(Species::FalsePositive, Confidence::percent(70))
            .disabled();
        let mut written = serde_json::to_value(&settings).unwrap();
        written.as_object_mut().unwrap().remove("updated");
        assert_eq!(
            written,
            json!({ "enabled": false, "defaultState": "safe", "target": { "possum": 80 }, "protect": { "false-positive": 70 } })
        );
    }
}
