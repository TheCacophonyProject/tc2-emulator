# Upstream-only patches

Changes for upstream repos that the emulator doesn't build, unlike `guest/patches`.
Each is against the repo's main branch at the time.

## Ordering

The Go repos require released versions of each other in their `go.mod` (go-api requires go-config and
so on). That loop between different versions is fine: each binary resolves its dependencies from its
own `go.mod`, so a patch in one repo only reaches another once the other's `go.mod` points at a release
that has it.

How the emulator builds (`scripts/build-*.sh`): each component is cloned at its pinned version and its
`guest/patches/<component>/*.patch` are applied in filename order. managementd gets go-config at the pinned cacophony-config
version (`go mod edit -require`; it needs v1.37.0 for the trap section). cacophony-config-sync is the package's binary. tc2-hat-controller and tc2-agent
get only their own patches. event-reporter has none in the emulator (v3.15.0); see `event-reporter/0001` below.

To upstream:
- Within a component, in numeric order.
- go-config is upstream as of v1.37.0 (all the patches the emulator carried, plus the xz deb and skip-unit-until-registered
  changes), pinned ahead of the salt channel in `guest/versions/overrides.txt`. management-interface's
  legacy comms to trap mapping does not compile without go-config's trap settings (management-interface
  v1.52.0 already requires v1.37.0), and `tc2-hat-controller/0001` below reads `[trap]`.
  So: bump go-config in tc2-hat-controller, then release it, and release management-interface.
- management-interface's changes (trap section mapping, go:embed, socket activation with idle exit, xz deb) are released
  in v1.52.0, pinned ahead of the salt channel in `guest/versions/overrides.txt`; managementd is built from that tag.
- Beyond Go: `saltops/0001` goes with management-interface's socket activation (see its entry), and the unit-file patches
  are independent of each other unless an entry says "on top of".

## Patches

- `event-reporter/0001-service-watcher-empty-journal.patch`: service-watcher exited with
  `[FATAL] unexpected end of JSON input` when `journalctl -u <unit> --output=json` printed nothing
  (a unit that fails before journald has a message from it), and so missed that failure and, being
  restarted, never saw it again. `getLogs` now skips blank lines (`parseLogs`, with tests), and a
  failure to get a unit's logs is logged and the `systemError` event is sent without them rather
  than ending the service. Against v3.15.0 (the emulator's pin; checked there only with `go test`,
  not built into the image). Found by `device_health::a_failed_service_is_reported` on a loaded
  guest: its unit now logs and runs 5s before failing so as not to hit it.
- `tc2-hat-controller/0001-trap-settings-from-portal.patch`: every tc2-hat-comms output
  (trap-control, simple, at-esl) reads how to act on classifications from `[trap]`
  (species, default state, durations), which act while `[comms] enable` is on; `[comms]`
  picks the output. Against main at fdaed59 (2026-11-12; moves the trap-duration/protect-duration check it added to `[trap]`). Bumps go-config
  to v1.37.0 (released, 2026-12-09), which removes the trap settings from `[comms]`; without the bump it doesn't compile.
  The emulator and real image build it as `guest/patches/tc2-hat-controller/0004`, the same change rebased onto the
  v0.36.1 release (it doesn't apply to it as is). v0.36.1 was tagged on the `update-signal` branch (2026-11-05), before
  main's PR #56 (c63a3af: the trap/protect duration fallback and the simple output's spin fix), so 0004 has those as
  well, and main doesn't have `update-signal`'s 14-field Tracking signal yet: the next release needs both.

  **at-esl** isn't a trap, so it has its own species list, `[comms] target-species`, and doesn't
  depend on anything but `[comms] enable`: see `tc2-hat-controller/0005`, `go-config/0001` and
  `management-interface/0001` (decided 2026-12-09, written 2026-12-15).
- `go-config/0001-comms-target-species-and-legacy-migration.patch`: `Comms.TargetSpecies`
  (`target-species`), which at-esl reads, and `Config.MigrateLegacyComms`, which moves the
  trap settings an older config file has in `[comms]` to `[trap]` (`trap-species` to
  `[comms] target-species` when `comms-out` is `at-esl`). Against v1.37.0. Also config sync of
  `[comms]` (API `comms`: `enabled`, `mode` as the output, with `uart` for trap-control, `target`,
  `bluetooth`, `powerOutput`, `powerUpDuration`, all both ways), and the rules for what comms needs
  of other sections (`ThermalMotionForComms`, `NeedsMediumPower`) that sync applies to
  thermal-motion and thermal-recorder when comms changes, and managementd shares.
- `cacophony-web/0001-comms-settings-in-place-of-trap-enabled.patch`: the `comms` device settings
  type (the API keeps settings as they are given, so the type and its JSON schema are what's
  checked), and no `enabled` in the `trap` settings: a trap works while comms is enabled with the
  `trap-control` or `simple` output, which is what "devices with active traps" looks for, and
  what browse's trap toggle sets (the toggle is only available when the device's comms mode is one of
  those: setting the output up is done on the device). Browse's UI and the Playwright specs were changed but not run.
- `management-interface/0001-at-esl-species-list-in-comms.patch`: Sidekick still sets
  and reads `trap-species` in `[comms]`. While the output is at-esl (the one in the request, or
  else the current one) managementd keeps it as `[comms] target-species` instead of moving it to
  `[trap]`, and reports that as `TrapSpecies`. Needs go-config/0001. Against v1.52.0.
- `tc2-hat-controller/0005-at-esl-own-species-list.patch`: at-esl sends the species in
  `[comms] target-species` (any non-false-positive at 50% if empty), whatever `[trap]` says, and
  tc2-hat-comms runs `MigrateLegacyComms` at start. Needs go-config/0001 and
  `tc2-hat-controller/0001` (the emulator's guest patch 0006 applies on top of 0004). 
- `tc2-hat-controller/0007-disable-the-trap-when-comms-stops.patch`: turning comms off, or changing
  its output, leaves the trap disabled: the running simple/trap-control output drives the pin low or
  sends DISABLE before tc2-hat-comms exits, and one that starts with comms disabled does it once.
  Since `[trap] enabled` is gone, this is what turning the trap off does. Goes with 0005.
- `tc2-hat-controller/0006-readme-comms-outputs.patch`: documents the tc2-hat-comms outputs and the
  settings each uses (also docs/comms-outputs.md here). Describes the behaviour with 0001, 0005 and
  go-config/0001.
- `saltops/0001-managementd-socket-activation.patch`: for management-interface's socket activation (in v1.52.0;
  managementd started by `managementd.socket`, exiting when idle). Enables `managementd.socket`
  instead of keeping `managementd` running, and the delayed restart after an update stops
  managementd and starts the socket, as restarting managementd alone wouldn't hand it the socket.
  Against dev at 8b8efca (2026-11-17). Doesn't bump the pinned management-interface version: it
  must go in with the release that has the patch, whose package has the socket unit.
- `saltops/0002-remove-ifupdown-nfs-common-console-setup.patch`: drops the `tc2/network-manager` state
  (the `eth0` debugging config, which nobody uses) and purges `ifupdown`, `nfs-common` and
  `console-setup`, none of which a TC2 uses, and which cost ~8s of CPU at boot. NetworkManager
  does the wifi and the modem's `usb0`, so ifupdown's `networking.service` and hotplug udev rule
  do nothing useful; `nfsrahead` runs and fails for every block device; and console-setup's udev
  rules set each virtual console's font and UTF-8 mode, for an HDMI console nobody uses.
  Against dev at 8b8efca (2026-11-17).
- `saltops/0003-remove-man-defer-logrotate.patch`: on top of 0002. Purges `man-db`, `manpages`,
  `manpages-dev` and `groff-base` (nobody reads a manpage on a TC2, and man-db's dpkg trigger
  rebuilds its index on package installs such as salt's updates), replacing the state that only
  disabled `man-db.timer`. Adds a `logrotate.timer` drop-in so logrotate runs 5 minutes after
  boot and then daily, instead of straight away at boot to catch up (the timer is `Persistent`).
  Against dev at 8b8efca (2026-11-17).
- `<repo>/0001-compress-deb-with-xz.patch` for `tc2-hat-controller`
  (event-reporter's is in v3.15.0, management-interface's is in v1.52.0, device-register's in v1.8.0): sets `deb.compression: xz` in each repo's
  `.goreleaser.yml` `nfpms:` entry. nfpm defaults to gzip, and the packages are downloaded over the
  cellular modem. A snapshot build of event-reporter 3.14.0 went from 4.03MB (gzip) to 3.49MB
  (xz), 13% smaller; zstd:19 gave 3.66MB. `goreleaser check` passes for each. Against main at
  cd3f251 (event-reporter), f9a1a39
  (management-interface) and fdaed59 (tc2-hat-controller), 2026-11-23. tc2-agent's cargo-deb
  already uses xz.
- `tc2-hat-controller/0003-i2c-service-requests-its-name-after-exporting.patch` (also `guest/patches/tc2-hat-controller/0003`, built
  into the real-device image and the emulator): tc2-hat-i2c requested `org.cacophony.i2c` first and exported its methods
  at the end of `startService()`, after opening the bus and pins. With `Type=dbus` (see 0002) systemd counts it
  started at the name, so tc2-agent's first ATtiny call could arrive before the methods existed, fail, and be
  retried 2s later (`dbus_attiny_command`), delaying the transfer loop. It now checks `NameHasOwner` first (so a second
  instance still stops before touching the hardware), exports, then requests the name. On a real device: 0 of 6 boots
  with agent I2C retries (agent transfer loop at 13.1-13.5s), against retries on 2 of 6 with 0002 alone and 3 of 4 stock
  (loop at ~15s). Against v0.36.1, 2026-11-25.
- `saltops/0004-thermal-recorder-starts-after-remount-fs.patch` (the image makes the same edit in `scripts/guest-setup.sh`, since salt
  would put the unit back): `thermal-recorder-py.service` is ordered after `systemd-remount-fs.service` only, not
  `local-fs.target systemd-modules-load.service`. local-fs.target is active ~8.8s into boot on a Pi Zero 2 W, and the
  recorder (7.7s of Python imports before it listens) was started at 9.0s, so the camera stream couldn't be taken before
  ~17.4s; now it starts at 6.7s and listens at 13.8s on a device (3 boots each, 3.6s earlier). It needs
  classifier-pipeline's retry of the system bus connection (below), because the recorder can then reach D-Bus before it's up. Note a drop-in
  with `After=` does not remove local-fs.target from the unit's list; the unit file has to change. Against dev at 8b8efca.
- `saltops/0005-medium-power-wake-hold.patch` (the image installs the same files in `scripts/guest-setup.sh`): the hold
  half of the medium power wake profile (docs/medium-power-wake-profile.md). Installs `/usr/bin/tc2-wake-profile-hold`
  (the same file as `guest/bin/tc2-wake-profile-hold`) and a `NetworkManager.service.d` drop-in that runs it as
  `ExecStartPre=-`, in the thermal-recorder-py state. Upstream it only after a classifier-pipeline release with
  `mediumpower/wakehold.py` (below), which releases the hold; before that every medium power boot waits the
  full 30s deadline. Keep the script in step with the guest copy. Against dev at ca26284 (after 0001-0004), 2026-12-08.
- classifier-pipeline: the emulator's former guest patches (the config watched before it's loaded, services forked
  before threads start and spawned on restart, fresh std streams after a fork, retrying the system bus and the ATtiny
  recording flag, the medium power temp directory, and the release of the medium power wake hold) are upstream on
  branch `classifier-startup-improvements`, with review changes and the wake-hold fix (27834513), in an open PR into
  master. The emulator installs that commit (`guest/versions/classifier-pipeline-git.txt`) until a pi release has it.
- `tc2-hat-controller/0002-order-hat-services-on-the-i2c-dbus-name.patch`: `tc2-hat-i2c.service` becomes
  `Type=dbus` with `BusName=org.cacophony.i2c` (started once it owns the name), and `tc2-hat-rtc` and
  `tc2-hat-attiny` get `After=` and `Wants=tc2-hat-i2c.service`. Both need that name at start and
  only i2c ordered itself before them (rtc had no order against it at all, and logged "will error the
  first time"). See `docs/service-startup.md`. Against v0.36.1 (also applies to main at fdaed59). The
  matching code change, so a transient "no I2C service" isn't read as a missing ATtiny, is
  `guest/patches/tc2-hat-controller/0002-attiny-wait-for-i2c-service-before-reprogramming.patch`
  (also for upstream). Deliberately not `Type=dbus` on tc2-hat-attiny: its start can include a
  firmware update, which a start timeout would kill, and tc2-agent isn't ordered after it (it starts
  early, before multi-user.target, which attiny waits for; ordering them would delay the agent at
  every boot).
- `tc2-hat-controller/0004-at-esl-lockout-minute-length-from-env.patch` (also `guest/patches/tc2-hat-controller/0005`): setting
  `TC2_AT_ESL_MINUTE_SECONDS` makes at-esl's lockout "minutes" that many seconds long, for both the prediction
  lockout (node register 0x05) and the battery lockout (0x12/0x13); the registers stay in minutes and nothing changes
  when it's unset. The lockout is at least a minute otherwise, and is timed with Go's monotonic clock, so a test
  can't shorten it by moving the clock. With it the emulator's e2e tests wait seconds rather than minutes. Unit tests
  for the parsing and the elapsed time. Against v0.36.1 and main at fdaed59.
