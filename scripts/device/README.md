# Real-device measurement scripts

Helpers used on 2026-11-25 and 2026-12-01 to time boots and the medium power path on a real TC2 flashed with
`make real-image`. They're not part of the build. They expect to run from `/tmp` (they call each other
as `/tmp/devssh.sh` etc.), so `cp scripts/device/* /tmp/` first. The device's address is hard-coded as
192.168.1.122 in the `ab-*`/`devrec2`/`devttff` scripts: find it with `findtc2.sh` (a LAN scan for a host that accepts
`images/real_ed25519` as `pi`; every flash gets a new random name, and `tc2-image.local` only works before it registers).

**stay-on-for gotcha:** tc2-hat-attiny powers the Pi off 5 minutes after every boot unless something asked it to stay
on, and the request is held in memory, so it resets on each reboot. Run `sudo stay-on-for 240` (retry until
org.cacophony.ATtiny exists) right after login, and again after every reboot. The scripts that reboot do it themselves.

- `devssh.sh HOST cmd...`: ssh to the device as pi with the real-device key. `gssh`: the same for the emulator guest (port 2222).
- `e2e-one.sh BINARY [filter]`: run one e2e test binary against the running emulator (`make e2e` without the rest).
- `replay.py`: replay a test recording through mediumpower's classifier process as fast as it takes frames, on an idle
  device (stop thermal-recorder-py first), to time the stages to a first prediction.
- `replay2.py` + `boot-replay2.sh`: the same replay **at boot**. Install `boot-replay2.sh` as `/usr/local/bin/boot-replay2.sh` and
  a `thermal-recorder-py.service.d` drop-in whose `ExecStart=` runs it (it replaces the recorder's ExecStart for that boot, logs
  to `/var/tmp/boot-replay.log` with uptime stamps, then execs the real recorder). To A/B a change, swap the file under test
  in site-packages between reboots and compare the uptime stamps (2+ boots per variant; boot timing is noisy and idle-device
  replays don't predict it). Remove the drop-in and wrapper afterwards.
- Gotchas: don't `pkill -f servemodel` over ssh (it matches your own command line; use `[s]ervemodel`); `time.time()` deltas
  inside a boot are unreliable (the clock steps when time sync lands), use uptime.
