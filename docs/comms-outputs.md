# tc2-hat-comms outputs

tc2-hat-comms passes the classifier's results (and the battery's) on to something connected to the
camera's UART header. `[comms]` in `/etc/cacophony/config.toml` chooses what:

```toml
[comms]
enable = true            # off by default
comms-out = "trap-control"
```

| `comms-out` | Baud | Sends | Uses |
|---|---|---|---|
| `trap-control` | 9600 | Controls a trap running spool-py: enable/disable, files, status | all of `[trap]` |
| `simple` | n/a | GPIO14 (the UART's TX pin) high while a trap should be active, low otherwise, e.g. for a relay | `[trap]` except `config` |
| `json-out` | 115200 | One JSON line per classified track, for third party devices | nothing |
| `at-esl` | 4800 | AT commands to a Celium ESL node: classifications and battery readings | `[comms] target-species` |

`uart` is the old name of `trap-control` (Sidekick writes it, and managementd and
`MigrateLegacyComms` rename it); tc2-hat-comms accepts both.

Enabling comms also needs the classifier to run, which managementd and config sync set up
(`[thermal-motion] run-classifier`, and `postprocess` for `at-esl`). `at-esl` works in low power mode;
the other outputs need medium or high power (low power with `[thermal-recorder] instant-classify`).

### `[trap]`: how a trap output acts on classifications

`trap-control` and `simple` decide whether the trap should be enabled from the section:

| Key | |
|---|---|
| `default-state` | `armed` (the default): enabled unless a species to protect has been seen. `safe`: disabled unless a species to trap has been seen. |
| `target-species` | Species to trap, each with the confidence (0 to 100) a classification needs. |
| `protect-species` | Species to protect, the same. A protect species wins over a target species. |
| `trap-duration` | How long the trap stays enabled after seeing a target species (default 1m). |
| `protect-duration` | How long it stays disabled after seeing a protect species (default 1m). |
| `config` | `trap-control` only: sent to the trap as its `config.json`. |

A zero or negative duration falls back to the default.

### `trap-control`

Talks to spool-py on a trap's PCB: it enables or disables the trap, uploads the trap's files and
status and history to the camera, and sends it `[trap] config`. Also exposes it to managementd's trap
page over D-Bus (`org.cacophony.trap`).

### `simple`

Drives GPIO14 low at start, then high or low by the `[trap]` rules above. It re-checks every 10 seconds,
or sooner when the trap duration is about to pass, and logs and sends an `enablingTrap` or
`disablingTrap` event with the reason each time the pin changes. It doesn't talk to the trap, so
`config` isn't used.

### `json-out`

For each track classified, writes `{"type":"classification","data":{"species":{"possum":80},"confidence":80}}`
followed by `\r\n`: the species with a confidence above 0, and the track's overall confidence.
It doesn't filter or look at `[trap]`.

### `at-esl`

Not a trap, so it has its own list: `[comms] target-species` (species to confidence, 0 to 100), whatever
`[trap]` says. With none, any classification of 50% or more other than `false-positive` is sent, and `any`
as a species matches any label at its confidence.

It acts on the classifier's post-processing of finished recordings (`TrackingReprocessed`), not
classifications made while recording. For each it sends `AT+CAM=<label>,<confidence>` to the node,
waking it first, then reads the node's lockout (register 0x05, in minutes, at least 1) and sends nothing
more until it has passed. A battery reading (`AT+CAMBAT=<hundredths of a volt>`) is sent when the battery
changes, then not again for the interval in registers 0x12 and 0x13 (default 3 hours). When each was last
sent is kept in `/var/lib/tc2-hat-controller/at-esl-state.json`, so it survives restarts.

### Turning comms off

Turning comms off, or changing its output, leaves a trap disabled rather than as it last was. The
running `simple` or `trap-control` output drives the pin low or sends the trap `DISABLE` before
tc2-hat-comms exits for the change, and a tc2-hat-comms that starts with comms disabled does the
same once (best effort: nothing may be connected), in case the camera lost power or crashed while
the trap was enabled. Other config changes, such as the species, don't disable it: it works out the
trap's state again when it restarts.

### Settings in the API

Config sync keeps `[comms]` (`enable`, `comms-out`, `target-species`, `bluetooth`, `power-output`,
`power-up-duration`) the same as the device's `comms` settings on the Cacophony API (`enabled`, `mode`,
`target`, `bluetooth`, `powerOutput`, `powerUpDuration`), both ways, as it does `[trap]`. Sidekick still
writes `[comms] trap-species`, `protect-species`, `trap-duration` and `protect-duration`: managementd
moves them to `[trap]`, except `trap-species` while the output is `at-esl`, where it's `[comms] target-species`.
