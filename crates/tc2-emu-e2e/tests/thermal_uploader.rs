//! thermal-uploader when the API can't be reached: a recording that can't be uploaded is
//! kept in /var/spool/cptv/failed-uploads rather than lost, and goes up once the API can be
//! reached again and the uploader (which retries failed files when it starts, and then on
//! a growing interval of 10 minutes or more) next runs.
//!
//! The camera's recordings are the RP2040's test recording, as in rp2040_test_recording.
//! The API is made unreachable to thermal-uploader alone, with systemd's IPAddressDeny for
//! the address it's on, so that the rest of the guest (the tests' ssh, the other services)
//! carries on. Packets to it are dropped, not refused, so each attempt takes the uploader's
//! 30s connection timeout and a file takes three, a minute and a half.
//!
//! Needs a freshly started emulator and the Cacophony API; run with `make e2e`.

use std::time::Duration;
use tc2_emu_e2e::{Guest, TEST_RECORDING_READY, TestDevice, wait_for};

/// The API's address in the guest (`server` in its config).
const API_ADDRESS: &str = "192.168.1.1";
const FAILED: &str = "/var/spool/cptv/failed-uploads";

fn set_api_denied(denied: bool) -> anyhow::Result<()> {
    let address = if denied { API_ADDRESS } else { "" };
    Guest::run(&format!(
        "sudo systemctl set-property --runtime thermal-uploader IPAddressDeny={address}"
    ))?;
    Ok(())
}

/// Lets thermal-uploader reach the API again however the test ends.
struct AllowApi;
impl Drop for AllowApi {
    fn drop(&mut self) {
        let _ = set_api_denied(false);
    }
}

fn failed_uploads() -> anyhow::Result<Vec<String>> {
    let output = Guest::run(&format!("ls {FAILED}"))?;
    Ok(output.lines().map(str::to_owned).collect())
}

#[test]
#[ignore = "needs a running emulator and API; run with `make e2e`"]
fn a_recording_is_kept_until_the_api_can_be_reached() -> anyhow::Result<()> {
    let device = TestDevice::set_up()?;
    let managementd = &device.managementd;
    managementd.set_always_on()?;
    // See rp2040_test_recording for why.
    std::thread::sleep(Duration::from_millis(1500));

    // The uploader has to have its place on the API first: it asks for it once, at the
    // start. Registering the device changed the config, which makes it exit and restart (and
    // it can again), so start it now and wait for this run to get as far as watching the
    // directory.
    Guest::run("sudo systemctl restart thermal-uploader")?;
    wait_for("thermal-uploader to be ready", Duration::from_secs(120), || {
        let log = Guest::run(
            "sudo journalctl -q -o cat _SYSTEMD_INVOCATION_ID=$(systemctl show -p InvocationID \
             --value thermal-uploader)",
        )?;
        Ok(log.contains("Watching /var/spool/cptv").then_some(()))
    })?;
    assert!(failed_uploads()?.iter().all(|f| !f.ends_with(".cptv")), "failed uploads to start with");

    let _allow = AllowApi;
    set_api_denied(true)?;
    let since = Guest::now()?;
    wait_for("tc2-agent to take a test recording", Duration::from_secs(60), || {
        managementd.take_short_test_recording().map(Some)
    })?;
    wait_for("test recording to finish", Duration::from_secs(60), || {
        Ok((managementd.thermal_status()?.status == TEST_RECORDING_READY).then_some(()))
    })?;

    // Three attempts at 30s each, then the file is put aside.
    wait_for("the recording to be set aside", Duration::from_secs(240), || {
        Ok(failed_uploads()?.iter().any(|f| f.ends_with(".cptv")).then_some(()))
    })?;
    let uploader = Guest::journal_since("thermal-uploader", since)?;
    assert!(
        uploader.contains("upload failed multiple times, moving file to failed uploads folder"),
        "thermal-uploader didn't say why:\n{uploader}"
    );
    let is_test_recording = |recording: &serde_json::Value| {
        recording["additionalMetadata"]["status"].as_str() == Some("test")
    };
    let on_api = device.user.thermal_recordings(device.project_id, device.device_id)?;
    assert!(!on_api.iter().any(is_test_recording), "the recording reached the API anyway");

    // The API is back, and the uploader starts again, as it does with the device after a
    // reboot.
    set_api_denied(false)?;
    Guest::run("sudo systemctl restart thermal-uploader")?;
    wait_for("the recording to reach the API", Duration::from_secs(120), || {
        Ok(device
            .user
            .thermal_recordings(device.project_id, device.device_id)?
            .into_iter()
            .find(is_test_recording))
    })?;
    wait_for("the failed uploads to be cleared", Duration::from_secs(60), || {
        Ok(failed_uploads()?.iter().all(|f| !f.ends_with(".cptv")).then_some(()))
    })?;
    let uploader = Guest::journal_since("thermal-uploader", since)?;
    assert!(
        uploader.contains("Success in uploading previously failed file"),
        "the uploader didn't retry the file:\n{uploader}"
    );
    Ok(())
}
