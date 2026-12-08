# Medium-power wake profile (design, 2026-11-30)

Status: **in the emulator image (`make image`), the Pi image build is not run. Functionally verified in the emulator (medium_power e2e: helper holds NetworkManager, the classifier's first prediction creates the flag, the helper releases 0.3s later). Not yet timed on a real Pi with the real flow.** Numbers are from boot-time
replays on a real Pi Zero 2 W (scripts/device/ boot-replay2.sh with temporary service-delay drop-ins; the A/B scripts have since been removed), 2 boots per row.

## Goal

In medium power mode (`use-low-power-mode` + `instant-classify`, the agent's `use_medium_power_mode()`)
the RP2040 wakes the Pi mid-recording and streams frames to tc2-agent -> thermal-recorder-py. Minimise the time
from Pi power-on to the first prediction, so a trap action can follow the classification.

## What the measurements say

First prediction, seconds of uptime (replay of test-recordings/cat.cptv at boot):

- Nothing delayed: 23.5, 23.7.
- Everything ordered after `network.target` held back (via `ExecStartPre=sleep 40` on NetworkManager): 20.0, 20.1.
- 19 named services held back: 19.06, 19.04.
- Single groups and services: cacophony reporters ~20.1, networking group ~20, cron ~21.2, ssh ~21.5,
  misc (version-reporter, e2scrub_reap, raspi-config, energy-savings) ~21, logrotate no effect.

So the achievable gain is **about 3.5 to 4.5s**, spread over many services. The earlier "-7s" (17.3s) was wrong: it
included systemd-timesyncd, which is `Before=sysinit.target`, so delaying it held back dbus, the hat services and
everything else (see `open-findings.md` / the memory notes).

NetworkManager is the best single lever only because it is `Before=network.target`: holding it also holds
cacophony-config-sync, device-register, dnsmasq, managementd, rc-local, rpi-power-on, salt-minion, ssh,
systemd-user-sessions, thermal-uploader and version-reporter. tc2-hat-i2c, tc2-hat-rtc, wpa_supplicant and
event-reporter are ordered *before* network.target, so they are not held (wpa_supplicant and event-reporter still
start at their normal time unless delayed separately).

## Proposed design

Defer `network.target` (not individual services) during a medium-power boot, and release it as soon as the first
classification is done or a deadline passes.

1. **Profile condition (decided 2026-11-30: config alone).** A helper `tc2-wake-profile-hold` runs as `ExecStartPre=`
   in a drop-in on `NetworkManager.service`. It holds only if all hold:
   - config.toml has use-low-power-mode and instant-classify true (same two keys as the agent),
   - uptime is under 60s (so a later NetworkManager restart is never held),
   - `/run/tc2/wake-hold-release` does not exist yet.
   The ATtiny RECORDING bit is **not** a condition (see "Wake signal"); the helper reads and logs it as a diagnostic
   while holding, so a real-device run shows how often it is set at that point.
2. **Hold.** Poll (0.2s) until `/run/tc2/wake-hold-release` appears or uptime reaches a deadline, then exit 0.
   Deadline proposal: uptime 30s (first prediction is ~19 to 20s with the profile, so ~10s of margin).
3. **Release signal.** thermal-recorder-py creates `/run/tc2/wake-hold-release` (once; it's never touched again
   that boot) at whichever comes first: its first medium-power prediction, the end of a recording without one, the
   classifier process stopping, medium power stopping, or at start-up when it won't classify (`run-classifier` off)
   or won't enter medium power at all (e.g. outside the recording window, since the hold checks the config alone).
   This is classifier-pipeline's `mediumpower/wakehold.py` (branch `classifier-startup-improvements`). A wake that streams no recording
   never releases it, so waits for the deadline.
4. **What is not held:** dbus, udev, tc2-hat-i2c/rtc/attiny, tc2-agent, thermal-recorder-py, timesyncd (never
   touch anything `Before=sysinit.target`).
5. **Upstream.** The release is in classifier-pipeline (branch `classifier-startup-improvements`, PR into master). The hold (this helper and the NetworkManager drop-in) is
   for saltops, which already installs thermal-recorder-py's units: `upstream-patches/saltops/0005`. The flag path
   is the contract between the two. The classifier release must reach devices first, or every medium-power boot
   waits for the full deadline.

Everything held is released together, so the services start in their normal relative order, just later.

## Wake signal: the ATtiny state register (found 2026-11-30)

The RP2040 does, in medium power mode, in `frame_processing.rs` (~739 and ~966): `tell_pi_to_wakeup()` then
`started_recording()`, which sets bit 2 (`RECORDING`) in ATtiny register 0x07 (the tc2-agent state: READY=bit 1,
RECORDING=bit 2, OFFLOAD=bit 5, AUDIO/THERMAL mode bits 4/6). The ATtiny stays powered while the Pi is off, so the bit is
already set when the Pi boots, and it is cleared by `stopped_recording()`. A scheduled or manual wake doesn't set it,
which is what the profile needs to tell wakes apart.

Reading it early works over the existing D-Bus service. Verified on the real Pi from a shell:

    busctl --system call org.cacophony.i2c /org/cacophony/i2c org.cacophony.i2c Tx yayii 0x25 3 7 188 123 3 1000

(`7 188 123` = register 7 + the CRC the classifier's `attiny.py` computes for a read) returned the state byte
(2 = READY, RECORDING clear, on an idle device) followed by its CRC. tc2-hat-i2c is up at ~13.9s on a normal boot,
NetworkManager would start at ~15.8s, so the helper waits for the bus name (short poll) and reads the bit at no cost.
Don't read /dev/i2c directly: the i2c service arbitrates the bus with the RP2040.

Not yet checked:
- **Race with tc2-agent** (starts ~14.0s): does anything it writes to register 0x07 at start-up (e.g. setting READY)
  preserve RECORDING? The firmware's own writes are read-modify-write; the agent's I haven't read. This can be tested
  in the emulator (medium_power e2e + a read of the register) before touching the Pi.
- **Stale bit:** if a Pi boots with RECORDING left set by an earlier crash, the hold would run to its deadline.
  The RP2040 clears a stale bit at its own start-up, so this should be rare; the deadline bounds the cost.
- BusyTimeout while the bus is held: the helper retries a few times, and if it can't read, it does not hold.

### Update: the RECORDING bit is transient (emulator poll + ATtiny source, 2026-11-30)

Polling the emulator hardware's `tc2_agent_state` through a real firmware-triggered wake (medium_power e2e):
state 2 (READY) with the Pi off; **6 (RECORDING set) the moment the RP2040 powers the Pi on; back to 2 about 15s later**,
when the cat scene's recording ended and the firmware's `stopped_recording()` cleared it. The emulated Pi needs ~35s
of uptime before the helper can read it, so the helper read 2 and did not hold.

From the ATtiny source (upstream/attiny1616/src/main.cpp): register 7 is zeroed by `powerRPiOffNow()` and
`requestRPiPowerOff()` and untouched by `powerOnRPi()`, so a bit the RP2040 sets after the wake survives the boot.
The ATtiny doesn't record *why* the Pi was powered on: scheduled, RTC and RP2040-recording wakes all go through
`REG_RP2040_PI_POWER_CTRL` bit 0. The emulated ATtiny (crates/tc2-emu-hw/src/attiny.rs) is a plain register file
and does not zero register 7 (or the others the real one zeroes) when the Pi powers off; that gap doesn't affect
this result but is a fidelity difference.

So RECORDING only says "a recording is in progress right now". The helper sees it only if the recording is still
running when it reads (~14s on a real Pi, ~35s on the emulator). A short recording leaves the profile off for that
wake (falls back to today's timing; harmless). Options: (A) keep it as is, accepting that miss; (B) hold on config
alone and release on "no recording is coming" (needs a release signal from the agent); (C) a firmware change: a
dedicated bit (bit 0 of register 7 is unused) that the RP2040 sets on a medium-power wake and the agent clears once
it has the recording. (C) is cleanest, and is a tc2-firmware patch plus an agent change.

## Observed in the emulator (2026-11-30, image built with the helper, patch 0007 and the drop-in)

medium_power e2e passed. In the wake boot: helper held NetworkManager at uptime 55.7s; first prediction logged at 65.36s; the flag (then `/run/tc2/first-prediction`) appeared and the helper logged "released: first prediction" at 65.65s; NetworkManager started at 66.3s. A visible cost: the e2e's "Pi is up" (ssh reachable) took 78s instead of 48s, because sshd is ordered after network.target and so waits for the first prediction. The emulator can't show the timing gain (its inference is ~30x slower).

## Costs and risks

- **Every medium-power-config boot is held**, including scheduled wakes, offloads and someone SSHing in: they see the
  network after the first prediction or the 30s deadline (a no-recording wake never produces a prediction, so it waits the
  full deadline, ~14s longer than today). Accepted for now; a dedicated firmware wake bit (option C above) would remove it.
- **Action latency.** A trap action needs whatever the held units provide (modem, config, uploader). The time from
  release to a usable network hasn't been measured; if it's several seconds it eats the gain for actions that need
  the network (open question 2).
- **managementd and salt-minion** are held too (they're after network.target). Whether anything needs them in the
  first 30s of a medium-power wake isn't established.
- The replay harness doesn't run the real agent, the RP2040 stream or the ATtiny, so the gain is unconfirmed on the
  real path. The emulator can't give absolute timings (inference ~30x slower) but its `medium_power` e2e can check
  the profile doesn't break the path.

## Open questions

1. (Answered above: the ATtiny RECORDING bit, subject to the agent-race check.)
2. Time from NetworkManager start to a usable connection on the real device (and the modem path).
3. Do config-sync, uploader, managementd or event-reporter misbehave when started ~10s late at boot?

## Test plan (when we implement)

1. Implement the helper + drop-in in scripts/guest-setup.sh and the real-device image path; classifier patch for the flag.
2. Real device: `devttff`-style boot measurements, undelayed vs profile, >=5 boots each, with the real agent
   and a real stream if possible (replay otherwise). Record the time to network-up too.
3. Emulator: `medium_power` e2e still passes; a non-medium-power boot is unchanged (profile condition false).
4. Check nothing started before the hold is affected (journal ordering).
