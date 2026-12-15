# Peripherals on the UART

The outputs themselves, and the settings each uses: [comms-outputs.md](comms-outputs.md). This is about emulating what they talk to.

`crates/tc2-emu-uart` is what's plugged into the TC2 HAT's UART: QEMU gives the guest a
16550 (`pci-serial`, linked as `/dev/serial0`) backed by `$STATE/uart.sock`, which it
connects to. tc2-hat-comms (tc2-hat-controller's `internal/tc2-hat-comms`) is the only user
of the UART, with one output at a time (`[comms] comms-out`), so there's a device for each
of its serial outputs. Tests plug in the one they need:

| `comms-out` | Device | Tests |
|---|---|---|
| `trap-control` (Sidekick's `uart` is stored as this) | `trap`: spool-py on a trap's PCB (docs/trap-emulator.md) | `trap.rs` |
| `at-esl` | `esl-node`: a Celium ESL node | `at_esl.rs` |
| `json-out` | `capture`: keeps each line written | `json_out.rs` |
| `simple` | none: it drives GPIO14 (the UART's TX pin) as a GPIO | `simple_output.rs` |

It's on by default, with the trap plugged in (`TC2_UART=0` leaves the UART out).

## Control API (:9200)

- `GET /device`, `PUT /device` with `{"device": "trap" | "esl-node" | "capture"}`.
  Plugging one in unplugs the other; each keeps its state (the trap its files, the node
  its registers), and the trap's timers keep running.
- `/trap/...`: see docs/trap-emulator.md.
- `GET /esl/state?since=N`: the registers that are set, faults, and the log: each line
  both ways, with what a received command asked for (`wake`, `classification`,
  `battery`, `register_dump`) or why it got `E^RROR`.
- `PATCH /esl/registers` with `{"05": 2}`: as the hub would set them over the network.
- `PATCH /esl/faults` with `silent` and/or `error_replies: n`.
- `GET /capture/state?since=N`: the lines written.

Every device's log is numbered from one counter, so a place in the log (`since`) means
the same whichever device is plugged in.

## The ESL node

It's modelled on what at-esl (`internal/tc2-hat-comms/at-esl.go`) sends and expects back,
as the node's firmware (`hub-and-node`, which at-esl's comments refer to) isn't available.
So it shows at-esl works as its author meant against a node that behaves as at-esl
assumes, and can't find a disagreement with a real node.

- 4800 baud (not that QEMU's UART cares). Commands end with a CR; LFs are ignored.
- Each command at-esl sends opens the port, wakes the node (`\r\rAT\r`), waits 50ms, sends
  the command, and reads until `O^K` or `E^RROR` (2s).
- `AT+CAM=<label>,<confidence>`: a classification. at-esl sends one for a target species
  at or above its confidence; with no target species, any label but `false-positive` at
  50% or more; `any` as a target species works the same, at its confidence.
- `AT+CAMBAT=<centivolts>`: a battery reading. tc2-hat-attiny reads the battery every 2
  minutes, but only signals a reading (`org.cacophony.attiny.Battery`) when the charge has
  changed by 5% or more since the last one it signalled, or the chemistry it detects
  changes, so a steady battery sends nothing after the first reading at boot. The test
  changes the emulated battery's voltage (tc2-emu-hw's `PATCH /attiny`) to get one.
- `AT+XCMD=<command><CRC16>`: a command for the node, byte stuffed (0x7e before 0x7e, CR,
  LF, ESC), with a CRC (reversed CCITT polynomial, 0xffff in, not inverted, low byte first)
  over the unstuffed command. at-esl sends `m00` and `m10`, which dump 80 bytes of
  registers from that row as `00: ff ff ...` lines.
- After a classification at-esl reads register 0x05: the minutes before it sends another
  (unset or 0: 1). After a battery reading, 0x12 and 0x13: the hours and minutes before the
  next (unset or 0: 3 hours). It saves when it last sent each, and the lockouts, in
  `/var/lib/tc2-hat-controller/at-esl-state.json`, so they survive restarts.

at-esl acts on `TrackingReprocessed` signals: the classifier's post-processing of a
finished recording, which managementd turns on (`[thermal-motion] postprocess`) for this
output. `tc2-emu-track --reprocessed` sends one.

It isn't a trap, so its species are `[comms] target-species`, not `[trap]`'s. Sidekick writes them as `[comms] trap-species`, as it always has;
managementd keeps that in `[comms]` as `target-species` while `comms-out` is `at-esl`, and
moves it to `[trap]` for the other outputs. go-config's `MigrateLegacyComms`, which
tc2-hat-comms runs at start, does the same for an older config file (guest patches go-config/0001,
management-interface/0001 and tc2-hat-controller/0006).

## The simple output

It takes the serial lock (and sets the UART multiplexer's GPIOs), then drives GPIO14 as a
plain output: high while the trap should be active, by the same rules as trap-control
(target and protect species, default state, trap and protect durations, from `[trap]`).
It makes `enablingTrap` and `disablingTrap` events. The emulated Pi's GPIOs are a
gpio-mockup chip numbered as the Pi's, so tests read the level from
`/sys/kernel/debug/gpio` in the guest.

## json-out

Each `Tracking` signal (classifications made while recording) is written as
`{"type":"classification","data":{"species":{...},"confidence":N}}` and CR LF, with every
species the prediction scored above 0, at 115200 baud. It doesn't look at the trap
settings.
