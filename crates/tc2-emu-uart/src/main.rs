//! A peripheral on the TC2's UART, for tc2-hat-comms' outputs: a trap running spool-py
//! (trap-control), a Celium ESL node (at-esl), or something that only listens (json-out).
//! Tests choose which is plugged in through the control API. QEMU gives the guest a 16550
//! UART (`pci-serial`, the guest's `/dev/serial0`) backed by a socket, which this connects
//! to. See docs/uart-emulator.md.

mod capture;
mod control;
mod esl;
mod log;
mod trap;
mod uart;

use anyhow::Context;
use clap::Parser;
use ::log::{debug, info};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

#[derive(Parser)]
struct Args {
    /// QEMU's chardev socket for the guest's UART.
    #[arg(long, env = "TC2_EMU_UART_SOCKET", default_value = "/state/uart.sock")]
    socket: PathBuf,
    /// Where to serve the control API.
    #[arg(long, env = "TC2_EMU_UART_LISTEN", default_value = "0.0.0.0:9200")]
    listen: String,
}

pub type SharedUart = Arc<Mutex<uart::Uart>>;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args = Args::parse();
    let uart: SharedUart = Arc::new(Mutex::new(uart::Uart::new(Instant::now())));

    let listener = tokio::net::TcpListener::bind(&args.listen)
        .await
        .with_context(|| format!("listening on {}", args.listen))?;
    info!("Control API on {}", args.listen);
    let api = control::router(uart.clone());
    tokio::spawn(async move { axum::serve(listener, api).await });

    // The trap's timers run whether or not the guest is connected.
    let ticker = uart.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            ticker.lock().unwrap().tick(Instant::now());
        }
    });

    loop {
        match serve(&args.socket, &uart).await {
            Ok(()) => info!("UART connection closed"),
            Err(e) => debug!("UART connection: {e:#}"),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Passes bytes between the guest's UART and the plugged in device until the connection
/// closes.
async fn serve(socket: &Path, uart: &SharedUart) -> anyhow::Result<()> {
    let stream = UnixStream::connect(socket)
        .await
        .with_context(|| format!("connecting to {}", socket.display()))?;
    info!("Connected to the guest's UART");
    let (mut reader, mut writer) = stream.into_split();
    uart.lock().unwrap().connected();

    let mut buf = [0u8; 4096];
    let mut flush = tokio::time::interval(Duration::from_millis(20));
    loop {
        tokio::select! {
            n = reader.read(&mut buf) => {
                let n = n?;
                if n == 0 {
                    return Ok(());
                }
                uart.lock().unwrap().receive(&buf[..n], Instant::now());
            }
            _ = flush.tick() => {}
        }
        let out = uart.lock().unwrap().take_outbox();
        if !out.is_empty() {
            writer.write_all(&out).await?;
        }
    }
}
