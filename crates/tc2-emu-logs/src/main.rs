//! The RP2040's log output, for the guest's journal.
//!
//! On a camera the RP2040's firmware logs through RTT, which openocd reads over SWD and
//! tc2-rp2040-logs prints, one line to a log with a syslog priority in front, for journald. The
//! emulated firmware (tc2-firmware-emu) logs with `env_logger` to its stderr instead, which
//! reached only the container's output. This sits at the end of a pipe from it:
//!
//!     tc2-firmware-emu ... 2>&1 | tc2-emu-logs --socket $STATE/rp2040-log.sock
//!
//! It passes every line on to its own stdout (so `docker logs` still shows them), and to
//! QEMU's virtio-serial port at `--socket`, with the level of each turned into a priority as
//! tc2-rp2040-logs does. A guest `cat` of the port under a unit called tc2-rp2040-logs then makes
//! `journalctl -u tc2-rp2040-logs -p warning` work as it does on a camera.
//!
//! The firmware must never wait for the guest, which isn't reading while it boots, is off, or
//! has the unit stopped (tc2-agent stops it to program the RP2040). So lines wait here in
//! memory, the oldest dropped past a limit, for the writer to send; QEMU holds the port back
//! until the guest opens it. A line is sent once: the writer carries on from where it was
//! if QEMU restarts or the connection drops, rather than replaying.

use clap::Parser;
use std::collections::VecDeque;
use std::io::{BufRead, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Lines kept for a guest that isn't reading, as bytes. Over this the oldest go.
const QUEUE_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Parser)]
struct Args {
    /// QEMU's server socket for the virtio-serial port to the guest.
    #[arg(long)]
    socket: std::path::PathBuf,
}

/// `line` without terminal colour codes (`ESC [ ... m`), which the firmware's logger writes
/// whether or not its output is a terminal.
fn strip_colours(line: &str) -> String {
    let mut plain = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            // Skip to the end of the sequence, which is a letter.
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            plain.push(c);
        }
    }
    plain
}

/// The syslog priority and message of a line `env_logger` wrote (`[time LEVEL  target]
/// message`), if it is the first line of a message. The module leads the message, to tell
/// them apart; the firmware's all start `tc2_firmware_emu::`.
fn parse_header(line: &str) -> Option<(u8, String)> {
    let rest = line.strip_prefix('[')?;
    let (header, message) = rest.split_once("] ")?;
    let mut fields = header.split_whitespace();
    let _time = fields.next()?;
    let priority = match fields.next()? {
        "ERROR" => 3,
        "WARN" => 4,
        "INFO" => 6,
        "DEBUG" | "TRACE" => 7,
        _ => return None,
    };
    Some(match fields.next() {
        Some(target) => {
            (priority, format!("{}: {message}", target.strip_prefix("tc2_firmware_emu::").unwrap_or(target)))
        }
        None => (priority, message.to_string()),
    })
}

/// Turns firmware log lines into journald's `<priority>message` lines. A line that isn't the
/// start of a message (a message of several lines) takes the priority of the last one.
struct Translator {
    priority: u8,
}

impl Translator {
    fn new() -> Self {
        Translator { priority: 6 }
    }

    fn line(&mut self, line: &str) -> String {
        match parse_header(line) {
            Some((priority, message)) => {
                self.priority = priority;
                format!("<{priority}>{message}\n")
            }
            None => format!("<{}>{line}\n", self.priority),
        }
    }
}

#[derive(Default)]
struct Queue {
    lines: VecDeque<String>,
    bytes: usize,
    dropped: usize,
}

struct Shared {
    queue: Mutex<Queue>,
    ready: Condvar,
}

impl Shared {
    fn push(&self, line: String) {
        let mut queue = self.queue.lock().unwrap();
        queue.bytes += line.len();
        queue.lines.push_back(line);
        while queue.bytes > QUEUE_LIMIT {
            let old = queue.lines.pop_front().expect("bytes > 0");
            queue.bytes -= old.len();
            queue.dropped += 1;
        }
        self.ready.notify_one();
    }

    /// Waits for a line.
    fn pop(&self) -> (String, usize) {
        let mut queue = self.queue.lock().unwrap();
        loop {
            if let Some(line) = queue.lines.pop_front() {
                queue.bytes -= line.len();
                let dropped = std::mem::take(&mut queue.dropped);
                return (line, dropped);
            }
            queue = self.ready.wait(queue).unwrap();
        }
    }
}

fn write_to_guest(shared: &Shared, socket: &std::path::Path) {
    loop {
        let mut stream = match UnixStream::connect(socket) {
            Ok(stream) => stream,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
        };
        loop {
            let (line, dropped) = shared.pop();
            if dropped > 0 {
                let note = format!("<4>tc2-emu-logs: dropped {dropped} lines while the guest wasn't reading\n");
                if stream.write_all(note.as_bytes()).is_err() {
                    break;
                }
            }
            if stream.write_all(line.as_bytes()).is_err() {
                break;
            }
        }
    }
}

fn main() {
    let args = Args::parse();
    let shared = Arc::new(Shared { queue: Mutex::default(), ready: Condvar::new() });
    {
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || write_to_guest(&shared, &args.socket));
    }
    let mut translator = Translator::new();
    let stdout = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        // Whatever a closed stdout does, the guest still gets its lines.
        let _ = writeln!(stdout.lock(), "{line}");
        shared.push(translator.line(&strip_colours(&line)));
    }
    // The firmware has ended; send what's left, then stop.
    while shared.queue.lock().unwrap().lines.len() > 0 {
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_become_priorities_and_the_module_leads_the_message() {
        let mut t = Translator::new();
        assert_eq!(
            t.line("[2026-12-15T01:12:27Z WARN  tc2_firmware_emu::sub_tasks] There are files to offload!"),
            "<4>sub_tasks: There are files to offload!\n"
        );
        assert_eq!(
            t.line("[2026-12-15T01:12:27Z INFO  tc2_firmware_emu::entry] Entering thermal mode"),
            "<6>entry: Entering thermal mode\n"
        );
        assert_eq!(t.line("[2026-12-15T01:12:27Z ERROR other::mod] bad"), "<3>other::mod: bad\n");
        assert_eq!(t.line("[2026-12-15T01:12:27Z DEBUG a] x"), "<7>a: x\n");
    }

    #[test]
    fn colour_codes_are_removed() {
        let line = "\x1b[90m[\x1b[0m2026-12-15T01:12:27Z \x1b[33mWARN \x1b[0m tc2_firmware_emu::sub_tasks\x1b[90m]\x1b[0m There are files to offload!";
        assert_eq!(
            Translator::new().line(&strip_colours(line)),
            "<4>sub_tasks: There are files to offload!\n"
        );
    }

    #[test]
    fn a_continuation_line_keeps_the_priority_of_its_message() {
        let mut t = Translator::new();
        t.line("[2026-12-15T01:12:27Z ERROR a] first");
        assert_eq!(t.line("  second line"), "<3>  second line\n");
        // Something that isn't a log line at the start is information.
        assert_eq!(Translator::new().line("thread panicked"), "<6>thread panicked\n");
    }
}
