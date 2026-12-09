//! Helpers for end-to-end tests: a client for the Cacophony API acting as a user
//! (mirroring cacophony-web's e2e-tests helpers), and one for the emulated
//! device's managementd, acting as Sidekick or the web UI, and a shell in the guest.
//!
//! Projects are called groups by the API and managementd; that name is kept only
//! in their paths and JSON fields.

use anyhow::{Context, bail};
use reqwest::blocking::{Client, RequestBuilder, Response};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

mod capture;
mod esl;
mod hardware;
mod trap;
mod uart;
pub use capture::*;
pub use esl::*;
pub use hardware::*;
pub use trap::*;
pub use uart::*;

pub fn api_url() -> String {
    std::env::var("TC2_E2E_API").unwrap_or_else(|_| "http://localhost:1080".into())
}

pub fn managementd_url() -> String {
    std::env::var("TC2_E2E_MANAGEMENTD").unwrap_or_else(|_| "http://localhost:8080".into())
}

/// The emulated hardware's control API (tc2-emu-hw).
pub fn hardware_url() -> String {
    std::env::var("TC2_E2E_HW").unwrap_or_else(|_| "http://localhost:9000".into())
}

/// The control API of what's plugged into the HAT's UART (tc2-emu-uart).
pub fn uart_url() -> String {
    std::env::var("TC2_E2E_UART").unwrap_or_else(|_| "http://localhost:9200".into())
}

/// A unique name like cacophony-web's getTestName, e.g. `tc2-emu_user-k3j9x2`.
pub fn test_name(kind: &str) -> String {
    format!("tc2-emu_{kind}-{:x}", rand::random::<u32>())
}

/// Polls `check` until it returns `Some`, or fails after `timeout`.
pub fn wait_for<T>(
    what: &str,
    timeout: Duration,
    mut check: impl FnMut() -> anyhow::Result<Option<T>>,
) -> anyhow::Result<T> {
    let deadline = Instant::now() + timeout;
    let mut last_error = None;
    loop {
        match check() {
            Ok(Some(value)) => return Ok(value),
            Ok(None) => {}
            Err(e) => last_error = Some(e),
        }
        if Instant::now() > deadline {
            match last_error {
                Some(e) => bail!("timed out after {timeout:?} waiting for {what}: {e:#}"),
                None => bail!("timed out after {timeout:?} waiting for {what}"),
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn client() -> Client {
    Client::builder().timeout(Duration::from_secs(30)).build().unwrap()
}

fn send_json<T: DeserializeOwned>(request: RequestBuilder) -> anyhow::Result<T> {
    let response = request.send()?;
    let status = response.status();
    let body = response.text()?;
    if !status.is_success() {
        bail!("{status}: {body}");
    }
    serde_json::from_str(&body).with_context(|| format!("parsing response {body}"))
}

/// A logged-in session on the Cacophony API, as a user or a device.
pub struct Session {
    /// JWT as returned by the API, sent as-is in the Authorization header.
    pub token: String,
    client: Client,
}

impl Session {
    pub fn request(&self, method: reqwest::Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}{path}", api_url()))
            .header("Authorization", &self.token)
    }

    pub fn get(&self, path: &str) -> RequestBuilder {
        self.request(reqwest::Method::GET, path)
    }

    pub fn post(&self, path: &str) -> RequestBuilder {
        self.request(reqwest::Method::POST, path)
    }
}

/// Anything that makes API requests with its own token. Requests only some kinds
/// of entity may make are inherent methods on that type; ones open to any entity
/// belong here as provided methods.
pub trait LoggedInEntity {
    fn session(&self) -> &Session;

    /// The device's settings on the API, as the web portal shows them. Users must
    /// be in the device's project; a device can only get its own.
    fn device_settings(&self, device_id: u64) -> anyhow::Result<Value> {
        let mut response: Value =
            send_json(self.session().get(&format!("/api/v1/devices/{device_id}/settings")))?;
        Ok(response["settings"].take())
    }

    /// Updates device settings as the web portal does. Each section needs its own
    /// `updated` time, which the device sync uses to pick the newest.
    fn update_device_settings(&self, device_id: u64, settings: Value) -> anyhow::Result<()> {
        let _: Value = send_json(
            self.session()
                .post(&format!("/api/v1/devices/{device_id}/settings"))
                .json(&json!({ "settings": settings })),
        )
        .context("updating device settings")?;
        Ok(())
    }
}

/// A user on the Cacophony API.
pub struct User {
    pub name: String,
    pub id: u64,
    pub session: Session,
}

impl LoggedInEntity for User {
    fn session(&self) -> &Session {
        &self.session
    }
}

#[derive(Deserialize)]
struct LoggedInUser {
    token: String,
    #[serde(rename = "userData")]
    user_data: UserData,
}

#[derive(Deserialize)]
struct UserData {
    id: u64,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ApiDevice {
    pub id: u64,
    pub device_name: String,
    #[serde(rename = "groupName")]
    pub project_name: String,
}

impl User {
    /// Registers a new user with a unique name, as createUser does in cacophony-web.
    pub fn create() -> anyhow::Result<Self> {
        let name = test_name("user");
        let client = client();
        let user: LoggedInUser =
            send_json(client.post(format!("{}/api/v1/users", api_url())).json(&json!({
                "userName": name,
                "password": "password",
                "email": format!("{name}@email.com"),
                "endUserAgreement": 3,
            })))
            .context("registering user")?;
        Ok(User { name, id: user.user_data.id, session: Session { token: user.token, client } })
    }

    /// Creates a project, of which this user becomes admin.
    pub fn create_project(&self, name: &str) -> anyhow::Result<ProjectAdmin<'_>> {
        let response: Value =
            send_json(self.session.post("/api/v1/groups").json(&json!({ "groupName": name })))
                .context("creating project")?;
        let project_id = response["groupId"].as_u64().context("no groupId in response")?;
        Ok(ProjectAdmin::assume(self, project_id))
    }

    /// Checks that this user is an admin of `project_id`, so that a setup mistake
    /// fails here rather than as a 403 later.
    pub fn as_admin_of(&self, project_id: u64) -> anyhow::Result<ProjectAdmin<'_>> {
        let response: Value = send_json(self.session.get(&format!("/api/v1/groups/{project_id}")))
            .with_context(|| format!("getting project {project_id}"))?;
        if response["group"]["admin"] != true {
            bail!("{} is not an admin of project {project_id}", self.name);
        }
        Ok(ProjectAdmin::assume(self, project_id))
    }

    /// Creates project `name` if it doesn't exist, returning creation success.
    /// Projects can only be looked up by their members.
    pub fn ensure_project_exists(&self, name: &str) -> anyhow::Result<bool> {
        let response =
            self.session.post("/api/v1/groups").json(&json!({ "groupName": name })).send()?;
        let status = response.status();
        let body = response.text()?;
        let in_use = serde_json::from_str::<Value>(&body).unwrap_or_default()["messages"]
            .as_array()
            .is_some_and(|messages| messages.iter().any(|m| m == "Group name in use"));
        match status.as_u16() {
            200..=299 => Ok(true),
            422 if in_use => Ok(false),
            _ => bail!("creating project {name}: {status}: {body}"),
        }
    }

    pub fn project_devices(&self, project: &str) -> anyhow::Result<Vec<ApiDevice>> {
        #[derive(Deserialize)]
        struct Devices {
            devices: Vec<ApiDevice>,
        }
        let devices: Devices =
            send_json(self.session.get(&format!("/api/v1/groups/{project}/devices")))?;
        Ok(devices.devices)
    }

    /// Thermal recordings of any length from `device_id` in a project, newest first.
    pub fn thermal_recordings(
        &self,
        project_id: u64,
        device_id: u64,
    ) -> anyhow::Result<Vec<Value>> {
        let response: Value = send_json(
            self.session.get(&format!("/api/v1/recordings/for-project/{project_id}")).query(&[
                ("types", "thermal"),
                ("devices", &device_id.to_string()),
                ("include-false-positives", "true"),
                // Without this the API applies a minimum duration. Not
                // `status-recordings`, which means only those under 2.5s.
                ("duration", "0"),
            ]),
        )?;
        Ok(response["recordings"].as_array().cloned().unwrap_or_default())
    }
}

/// A user acting as an admin of one project. Admin rights are per project, so
/// requests that need them are methods here, implicitly on `project_id`.
pub struct ProjectAdmin<'a> {
    pub user: &'a User,
    pub project_id: u64,
}

impl<'a> ProjectAdmin<'a> {
    /// Without checking `user` is an admin: prefer `User::create_project` or
    /// `User::as_admin_of`. For tests that a non-admin is refused.
    pub fn assume(user: &'a User, project_id: u64) -> Self {
        ProjectAdmin { user, project_id }
    }

    /// Adds `user` to the project, or changes their admin status if already in it.
    pub fn add_user(&self, user: &User, admin: bool) -> anyhow::Result<()> {
        let _: Value = send_json(self.session().post("/api/v1/groups/users").json(&json!({
            "groupId": self.project_id,
            "userId": user.id,
            "admin": admin,
        })))
        .with_context(|| format!("adding {} to project {}", user.name, self.project_id))?;
        Ok(())
    }
}

impl LoggedInEntity for ProjectAdmin<'_> {
    fn session(&self) -> &Session {
        self.user.session()
    }
}

/// The emulated device's managementd HTTP API, as its web UI uses it, or as Sidekick
/// does with [`Managementd::as_sidekick`].
pub struct Managementd {
    client: Client,
    sidekick: bool,
}

/// managementd's /api/device-info.
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct DeviceInfo {
    pub devicename: String,
    #[serde(rename = "groupname")]
    pub projectname: String,
    #[serde(rename = "deviceID")]
    pub device_id: u64,
}

/// managementd's /api/thermal/thermal-status; `status` is tc2-agent's
/// TestRecordingStatus.
#[derive(Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct ThermalStatus {
    pub mode: i32,
    pub status: i32,
}

pub const TEST_RECORDING_READY: i32 = 1;

impl Managementd {
    pub fn new() -> Self {
        Managementd { client: client(), sidekick: false }
    }

    /// managementd as Sidekick uses it. managementd tells its web UI apart by a
    /// header, and changes the power mode Sidekick sets and sees for the medium
    /// power mode, which Sidekick doesn't know about.
    pub fn as_sidekick(&self) -> Managementd {
        Managementd { client: self.client.clone(), sidekick: true }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> RequestBuilder {
        let request = self
            .client
            .request(method, format!("{}/api{path}", managementd_url()))
            // Fixed credentials in managementd.
            .basic_auth("admin", Some("feathers"));
        if self.sidekick { request } else { request.header("X-Client", "management-interface") }
    }

    fn send(&self, request: RequestBuilder) -> anyhow::Result<Response> {
        let response = request.send()?;
        if !response.status().is_success() {
            let status = response.status();
            bail!("{status}: {}", response.text()?);
        }
        Ok(response)
    }

    pub fn device_info(&self) -> anyhow::Result<DeviceInfo> {
        send_json(self.request(reqwest::Method::GET, "/device-info"))
    }

    /// Moves and/or renames the device, authorized by `user`, as Sidekick does.
    /// `user` only needs to be in `project`: managementd always sends a project,
    /// filling in the current one, so the API's admin check for a rename alone
    /// never applies.
    pub fn reregister_authorized(
        &self,
        user: &User,
        project: &str,
        name: &str,
    ) -> anyhow::Result<()> {
        self.send(self.request(reqwest::Method::POST, "/reregister-authorized").json(&json!({
            "newGroup": project,
            "newName": name,
            "authorizedUser": user.session.token,
        })))?;
        Ok(())
    }

    /// The device's config sections, as `/api/config` returns them: keyed by
    /// camelCase section name, with Go field names inside.
    pub fn config(&self) -> anyhow::Result<Value> {
        let mut config: Value = send_json(self.request(reqwest::Method::GET, "/config"))?;
        Ok(config["values"].take())
    }

    /// Turns comms on or off, and picks its output, as Sidekick does.
    pub fn set_comms(&self, comms: CommsSettings) -> anyhow::Result<()> {
        self.set_config("comms", serde_json::to_value(comms)?)
    }

    /// The device's `[comms]`, as Sidekick reads it.
    pub fn comms_config(&self) -> anyhow::Result<CommsConfig> {
        let comms = self.config()?["comms"].take();
        serde_json::from_value(comms.clone()).with_context(|| format!("reading [comms]: {comms}"))
    }

    /// The device's `[trap]`.
    pub fn trap_config(&self) -> anyhow::Result<TrapConfig> {
        let trap = self.config()?["trap"].take();
        serde_json::from_value(trap.clone()).with_context(|| format!("reading [trap]: {trap}"))
    }

    /// Writes keys of one config section (e.g. `thermal-recorder`, with mapstructure
    /// keys like `use-low-power-mode`), as the web UI's config page and Sidekick do.
    /// The device stamps `updated`.
    pub fn set_config(&self, section: &str, config: Value) -> anyhow::Result<()> {
        self.send(
            self.request(reqwest::Method::POST, "/config")
                .form(&[("section", section), ("config", &config.to_string())]),
        )?;
        Ok(())
    }

    /// The audio recording form of the web UI.
    pub fn set_audio_recording(&self, mode: &str, seed: u32) -> anyhow::Result<()> {
        self.send(
            self.request(reqwest::Method::POST, "/audiorecording")
                .form(&[("audio-mode", mode), ("audio-seed", &seed.to_string())]),
        )?;
        Ok(())
    }

    /// Sets the battery chemistry and/or cell count, as the battery page does. An
    /// empty chemistry or zero cell count is left for the device to detect.
    pub fn set_battery_config(&self, chemistry: &str, cell_count: u32) -> anyhow::Result<()> {
        self.send(
            self.request(reqwest::Method::POST, "/battery/config")
                .json(&json!({ "chemistry": chemistry, "cellCount": cell_count })),
        )?;
        Ok(())
    }

    /// Goes back to detecting the battery, as the battery page does.
    pub fn clear_battery_config(&self) -> anyhow::Result<()> {
        self.send(self.request(reqwest::Method::DELETE, "/battery/config"))?;
        Ok(())
    }

    /// Rewrites the device's location as it is, so the config file changes and
    /// cacophony-config-sync runs (after its delay), as it would after Sidekick edits.
    /// Nothing else prompts a sync of portal changes: it otherwise runs at start,
    /// when the modem connects, and daily.
    pub fn trigger_config_sync(&self) -> anyhow::Result<()> {
        let location = self.config()?["location"].clone();
        let coordinate = |key: &str| location[key].as_f64().unwrap_or_default().to_string();
        self.send(self.request(reqwest::Method::POST, "/location").form(&[
            ("latitude", coordinate("Latitude")),
            ("longitude", coordinate("Longitude")),
            ("altitude", "0".into()),
            ("accuracy", "0".into()),
            ("timestamp", "0".into()),
        ]))?;
        Ok(())
    }

    /// Records 24 hours a day, as Sidekick's camera settings write it. With the real
    /// tc2-firmware, a device outside its recording window in high power mode tells
    /// the ATtiny the Pi may sleep, and the Pi powers off; tests that need the Pi to
    /// stay up set this.
    pub fn set_always_on(&self) -> anyhow::Result<()> {
        self.set_config("windows", json!({ "start-recording": "12:00", "stop-recording": "12:00" }))
    }

    /// A test recording as Sidekick and the web UI's camera page take one. managementd
    /// picks who makes it by power mode: in high power mode, thermal-recorder records
    /// the frames tc2-agent streams from the RP2040; in low and medium power mode, the
    /// RP2040 records to its flash and offloads the file to the Pi.
    pub fn take_snapshot_recording(&self) -> anyhow::Result<()> {
        self.send(self.request(reqwest::Method::PUT, "/camera/snapshot-recording"))?;
        Ok(())
    }

    /// A test recording from the web UI's low power thermal recording page: the
    /// RP2040 records it to its flash and offloads the file to the Pi, whatever the
    /// power mode.
    pub fn take_short_test_recording(&self) -> anyhow::Result<String> {
        send_json(self.request(reqwest::Method::PUT, "/thermal/short-test-recording"))
    }

    pub fn thermal_status(&self) -> anyhow::Result<ThermalStatus> {
        send_json(self.request(reqwest::Method::GET, "/thermal/thermal-status"))
    }

    /// The trap page's status: the trap's own, or how far tc2-hat-comms has got connecting
    /// to it.
    pub fn trap_status(&self) -> anyhow::Result<TrapPageStatus> {
        send_json(self.request(reqwest::Method::GET, "/trap/status"))
    }

    /// One of the trap page's actions, e.g. `restart`, `door/1/open` or `cage/hold`. The
    /// error has the reason the trap or tc2-hat-comms gave for refusing it.
    pub fn trap_action(&self, action: &str) -> anyhow::Result<()> {
        self.send(self.request(reqwest::Method::POST, &format!("/trap/{action}")))?;
        Ok(())
    }

    /// The messages tc2-hat-comms sent to and got from the trap, newest first, as the
    /// trap page's history shows them.
    pub fn trap_history(&self) -> anyhow::Result<Vec<HistoryEntry>> {
        send_json(self.request(reqwest::Method::GET, "/trap/history"))
    }
}

/// A registered device moved into a new user's project, as after `new_device_setup`.
pub struct TestDevice {
    pub managementd: Managementd,
    pub user: User,
    pub project: String,
    pub project_id: u64,
    pub device_id: u64,
}

impl TestDevice {
    /// Waits for the emulated device to register, then has a new user move it into
    /// a new project. With no device of the same name there to take over, that
    /// makes a new device, so it gets a new id each time.
    pub fn set_up() -> anyhow::Result<Self> {
        let managementd = Managementd::new();
        let user = User::create()?;
        user.ensure_project_exists("new")?;
        wait_for("device to register", Duration::from_secs(300), || {
            Ok(managementd.device_info().ok().filter(|info| info.device_id != 0))
        })?;
        let project = test_name("project");
        let project_id = user.create_project(&project)?.project_id;
        let old_device_id = managementd.device_info()?.device_id;
        managementd.reregister_authorized(&user, &project, &test_name("device"))?;
        // managementd can report the old device for a moment after reregistering.
        let device_id = wait_for("device to reregister", Duration::from_secs(30), || {
            Ok(Some(managementd.device_info()?.device_id).filter(|id| *id != old_device_id))
        })?;
        // An earlier test may have left the RP2040 asleep (it shuts itself down as an audio
        // only device, even with the Pi on), out of the agent's reach until its alarm. With
        // it unreachable the agent and the services that need it restart over and over,
        // loading the guest. Its power restored, it takes the agent's config as it is now.
        if Hardware::state().is_ok_and(|state| state.rp2040_asleep && !state.pi_off) {
            Hardware::wake_rp2040()?;
        }
        Ok(TestDevice { managementd, user, project, project_id, device_id })
    }

    /// `user`, as the admin of the project it created.
    pub fn admin(&self) -> ProjectAdmin<'_> {
        ProjectAdmin::assume(&self.user, self.project_id)
    }

    pub fn settings(&self) -> anyhow::Result<Value> {
        self.user.device_settings(self.device_id)
    }
}

/// An `updated` time for a settings section as the web portal makes it. It's the
/// device's time, not the host's: the emulated clock starts at a fixed time of day
/// (`TC2_START_TIME`), hours ahead of the host's, and config sync takes the newer
/// change, so a portal change stamped with the host's time would look older than the
/// device's. (It's the host's if the hardware API can't be reached.)
pub fn now_iso() -> String {
    Hardware::rtc_now()
        .unwrap_or_else(|_| chrono::Utc::now())
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// The emulated RP2040's control port (tc2-firmware-emu's, see its src/emulator/control.rs),
/// to change what its Lepton sees.
pub struct Scenes;

impl Scenes {
    fn ask(request: &str) -> anyhow::Result<String> {
        use std::io::{BufRead, Write};
        let address = std::env::var("TC2_E2E_FIRMWARE").unwrap_or_else(|_| "localhost:9100".into());
        let mut stream = std::net::TcpStream::connect(&address)
            .with_context(|| format!("connecting to the firmware's control port at {address}"))?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        writeln!(stream, "{request}")?;
        let mut reply = String::new();
        std::io::BufReader::new(stream).read_line(&mut reply)?;
        let reply = reply.trim().to_string();
        if reply.starts_with("error") {
            bail!("`{request}`: {reply}");
        }
        Ok(reply)
    }

    /// The Lepton shows the scene (a CPTV file in the emulator's fixtures, by name) and
    /// then goes back to the held frame.
    pub fn play(name: &str) -> anyhow::Result<()> {
        Self::ask(&format!("play {name}")).map(|_| ())
    }

    /// The Lepton goes back to the held frame at once.
    pub fn hold() -> anyhow::Result<()> {
        Self::ask("hold").map(|_| ())
    }

    /// `hold`, `entering NAME` or `playing NAME`.
    pub fn status() -> anyhow::Result<String> {
        Self::ask("status")
    }
}

/// A shell in the emulated guest over SSH, as `make ssh` gives. `TC2_E2E_SSH` is the
/// `host:port` to reach the guest's SSH on (default `localhost:2222`) and
/// `TC2_E2E_SSH_KEY` the test key (default `images/id_ed25519`).
pub struct Guest;

impl Guest {
    /// Runs `command` as `pi` (which can `sudo`) and returns its stdout and stderr
    /// together, whether or not it succeeded, and its exit code.
    pub fn run_any(command: &str) -> anyhow::Result<(i32, String)> {
        let target = std::env::var("TC2_E2E_SSH").unwrap_or_else(|_| "localhost:2222".into());
        let key = std::env::var("TC2_E2E_SSH_KEY").unwrap_or_else(|_| "images/id_ed25519".into());
        let (host, port) = target.rsplit_once(':').context("TC2_E2E_SSH isn't host:port")?;
        let output = std::process::Command::new("ssh")
            .args(["-i", &key, "-p", port])
            .args(["-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null"])
            .args(["-o", "LogLevel=ERROR", "-o", "ConnectTimeout=10"])
            // One connection shared by every command, and by the test binaries that
            // follow, since logging in to the emulated guest takes seconds. ssh starts
            // the connection with the first command and it lingers for a minute after
            // the last; a stale one (the guest rebooted) is replaced.
            .args(["-o", "ControlMaster=auto", "-o", "ControlPersist=60"])
            .args(["-o", "ControlPath=/tmp/tc2-e2e-ssh-%C"])
            .arg(format!("pi@{host}"))
            // So that one string with its own redirects and pipes runs as written.
            .arg(format!("sh -c {}", shell_quote(&format!("{command} 2>&1"))))
            .output()
            .context("couldn't run ssh")?;
        let code = output.status.code().unwrap_or(-1);
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        // ssh's own failure (the command's output is all on stdout), as opposed to the
        // command's.
        if code == 255 {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("ssh to the guest failed: {stderr}{text}");
        }
        Ok((code, text))
    }

    /// Whether the guest runs the real tc2-agent against the emulated RP2040
    /// (the default), rather than the tc2-emu-agent stand-in (`TC2_AGENT=stand-in`).
    pub fn runs_real_agent() -> anyhow::Result<bool> {
        Ok(Self::run("cat /proc/cmdline")?
            .split_whitespace()
            .any(|arg| arg == "tc2-emu.agent=real"))
    }

    /// The guest's clock, to the second, for `journal_since`. Under `make e2e` it's hours
    /// ahead of the host's (`E2E_START_TIME`), so it's only comparable with the guest's own
    /// times.
    pub fn now() -> anyhow::Result<chrono::DateTime<chrono::Utc>> {
        let output = Self::run("date +%s")?;
        let secs = output.trim().parse().with_context(|| format!("the guest's clock: {output:?}"))?;
        chrono::DateTime::from_timestamp(secs, 0).with_context(|| format!("the guest's clock is out of range: {secs}"))
    }

    /// `unit`'s journal messages since `since` (from [`Guest::now`]), one per line.
    pub fn journal_since(unit: &str, since: chrono::DateTime<chrono::Utc>) -> anyhow::Result<String> {
        Self::run(&format!("journalctl -q -o cat -u {unit} --since @{}", since.timestamp()))
    }

    /// Starts the shared SSH connection in the background, retrying until the guest's
    /// sshd is up, so that the slow first login overlaps with other waiting (the
    /// device booting and registering) rather than adding to the first command.
    pub fn connect_in_background() -> std::thread::JoinHandle<()> {
        std::thread::spawn(|| {
            let _ = wait_for("guest ssh", Duration::from_secs(300), || Self::run("true").map(Some));
        })
    }

    /// Like `run_any`, but fails if the command does.
    pub fn run(command: &str) -> anyhow::Result<String> {
        let (code, output) = Self::run_any(command)?;
        if code != 0 {
            bail!("`{command}` in the guest exited with {code}: {output}");
        }
        Ok(output)
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
