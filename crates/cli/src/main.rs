use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand};
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};
use qrcode::{QrCode, render::unicode};
use std::{
    path::{Component, Path, PathBuf},
    time::Duration,
};
use teleport_core::{Options, Progress, Summary};
use tokio::io::{self, AsyncWriteExt};

#[derive(Parser)]
#[command(
    name = "teleport",
    version,
    about = "Encrypted file transfer over Iroh and QUIC"
)]
struct CommandLine {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Share explicitly selected files or folders; use - to read stdin.
    Send(Send),
    /// Receive into a folder without overwriting existing files.
    Get(Get),
    /// Resume a transfer with the same ticket and destination.
    Resume(Get),
    /// Show completed local transfers without storing tickets or filenames.
    History {
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=200))]
        limit: u32,
    },
    /// Browse for opt-in Teleport announcements on this network.
    Devices {
        #[arg(long, default_value = "3s", value_parser = parse_discovery_timeout)]
        timeout: Duration,
    },
}

#[derive(Args)]
struct Send {
    #[arg(required = true, value_name = "PATH")]
    paths: Vec<PathBuf>,
    /// Display a scannable ticket in the terminal.
    #[arg(long)]
    qr: bool,
    /// Advertise an anonymous Teleport presence over local mDNS; never shares the ticket.
    #[arg(long)]
    announce: bool,
    /// Stop sharing after this duration (e.g. 10m, 2h).
    #[arg(long, default_value = "15m", value_parser = parse_expiry)]
    expires: Duration,
    /// Share stdin under this file name.
    #[arg(long, default_value = "stdin.bin")]
    name: String,
    #[command(flatten)]
    transport: Transport,
}

#[derive(Args)]
struct Get {
    /// The complete ticket displayed on the sender.
    ticket: String,
    /// Output directory. Reuse it when resuming.
    #[arg(short, long, default_value = ".")]
    output: PathBuf,
    /// Stream a verified single file to stdout instead of keeping it.
    #[arg(long, conflicts_with = "output")]
    stdout: bool,
    #[command(flatten)]
    transport: Transport,
}

#[derive(Args)]
struct Transport {
    /// Use direct local connectivity without a relay.
    #[arg(long)]
    local: bool,
    /// Limit bytes per second, e.g. 50MB or 16MiB.
    #[arg(long, value_parser = parse_limit)]
    limit: Option<u64>,
    /// Number of concurrent data streams.
    #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u8).range(1..=16))]
    parallel: u8,
}

impl Transport {
    fn options(&self, expires: Duration) -> Options {
        Options {
            local_only: self.local,
            expires,
            limit_bps: self.limit,
            parallelism: self.parallel.into(),
        }
    }
}

fn parse_expiry(text: &str) -> Result<Duration> {
    let duration = humantime::parse_duration(text)?;
    ensure!(
        (Duration::from_secs(1)..=Duration::from_secs(86400)).contains(&duration),
        "expected an expiry between 1 second and 24 hours"
    );
    Ok(duration)
}

fn parse_discovery_timeout(text: &str) -> Result<Duration> {
    let delay = humantime::parse_duration(text)?;
    ensure!(
        (Duration::from_millis(50)..=Duration::from_secs(10)).contains(&delay),
        "scan between 50ms and 10s"
    );
    Ok(delay)
}

fn parse_limit(text: &str) -> Result<u64> {
    let text = text.trim().trim_end_matches("/s").to_ascii_uppercase();
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let count: u64 = text[..split]
        .parse()
        .context("expected a positive integer")?;
    let unit = match &text[split..] {
        "" | "B" => 1,
        "KB" => 1_000,
        "MB" => 1_000_000,
        "GB" => 1_000_000_000,
        "KIB" => 1 << 10,
        "MIB" => 1 << 20,
        "GIB" => 1 << 30,
        _ => bail!("expected B/KB/MB/GB/KiB/MiB/GiB"),
    };
    ensure!(count > 0, "expected a positive limit");
    count
        .checked_mul(unit)
        .context("limit exceeds supported range")
}

fn single_name(s: &str) -> Result<&Path> {
    let path = Path::new(s);
    let mut parts = path.components();
    ensure!(
        !s.contains(['/', '\\'])
            && matches!(parts.next(), Some(Component::Normal(_)))
            && parts.next().is_none(),
        "expected a single filename"
    );
    Ok(path)
}

async fn send(args: Send) -> Result<()> {
    let mut paths = args.paths;
    let stdin = if paths.iter().any(|p| p == Path::new("-")) {
        ensure!(
            paths.len() == 1,
            "stdin cannot be combined with other paths"
        );
        let temp = tempfile::tempdir().context("create temporary stdin spool")?;
        let output = temp.path().join(single_name(&args.name)?);
        let mut file = tokio::fs::File::create(&output).await?;
        io::copy(&mut io::stdin(), &mut file).await?;
        file.flush().await?;
        drop(file);
        paths = vec![output];
        Some(temp)
    } else {
        None
    };
    let share = teleport_core::share(paths, args.transport.options(args.expires)).await?;
    if !args.transport.local && !share.advertises_relay() {
        eprintln!("No relay route is listed in this ticket. Only direct routes are available.");
    }
    let _announcement = if args.announce {
        if let Some(port) = share.udp_port() {
            match tokio::task::spawn_blocking(move || teleport_state::announce(port)).await {
                Ok(Ok(announcement)) => {
                    eprintln!(
                        "Announcing anonymous presence as {}. The ticket is still required.",
                        announcement.id()
                    );
                    Some(announcement)
                }
                Ok(Err(err)) => {
                    eprintln!("Could not announce on this LAN: {err}");
                    None
                }
                Err(err) => {
                    eprintln!("Discovery worker did not start: {err}");
                    None
                }
            }
        } else {
            eprintln!("No IPv4 listener available for an mDNS announcement.");
            None
        }
    } else {
        None
    };
    println!("{}", share.ticket);
    std::io::Write::flush(&mut std::io::stdout())?;
    if args.qr {
        match QrCode::new(share.ticket.as_bytes()) {
            Ok(code) => eprintln!("{}", code.render::<unicode::Dense1x2>().build()),
            Err(_) => eprintln!("Ticket is too large for a QR code; share the printed ticket."),
        }
    }
    eprintln!(
        "Sharing {} file(s), {}. Keep this process running until the receiver finishes.",
        share.summary.files,
        indicatif::HumanBytes(share.summary.bytes)
    );
    tokio::select! {
        result = share.wait() => result?,
        signal = tokio::signal::ctrl_c() => signal?,
    }
    share.close().await;
    drop(stdin);
    Ok(())
}

async fn receive(args: Get) -> Result<()> {
    let staging = if args.stdout {
        Some(tempfile::tempdir()?)
    } else {
        None
    };
    let dir = staging
        .as_ref()
        .map_or(args.output, |temp| temp.path().to_owned());
    let display = ProgressBar::new(0);
    display.set_draw_target(ProgressDrawTarget::stderr());
    display.set_style(ProgressStyle::with_template(
        "{bar:32.cyan/blue} {bytes}/{total_bytes} {bytes_per_sec} {eta}",
    )?);
    let updates = display.clone();
    let Summary {
        files,
        bytes,
        names,
    } = teleport_core::receive(
        &args.ticket,
        dir.clone(),
        args.transport.options(Duration::from_secs(15 * 60)),
        move |progress: Progress| {
            updates.set_length(progress.total);
            updates.set_position(progress.completed);
        },
    )
    .await?;
    display.finish_and_clear();
    if args.stdout {
        ensure!(
            files == 1 && names.len() == 1,
            "stdout requires exactly one file"
        );
        let file_path = dir.join(single_name(&names[0])?);
        ensure!(
            tokio::fs::symlink_metadata(&file_path).await?.is_file(),
            "stdout requires one file and cannot emit a directory"
        );
        let mut file = tokio::fs::File::open(&file_path).await?;
        let mut out = io::stdout();
        io::copy(&mut file, &mut out).await?;
        out.flush().await?;
    } else {
        eprintln!(
            "Received {files} file(s), {}.",
            indicatif::HumanBytes(bytes)
        );
    }
    match tokio::task::spawn_blocking(move || {
        teleport_state::History::open()?.record(
            teleport_state::Direction::Received,
            files as u64,
            bytes,
        )
    })
    .await
    {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            eprintln!("Files received, but local history could not be saved: {error}")
        }
        Err(error) => eprintln!("Files received, but the history worker failed: {error}"),
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    match CommandLine::parse().command {
        Command::Send(args) => send(args).await,
        Command::Get(args) | Command::Resume(args) => receive(args).await,
        Command::History { limit } => {
            let transfers =
                tokio::task::spawn_blocking(move || teleport_state::History::open()?.list(limit))
                    .await??;
            if transfers.is_empty() {
                println!("No completed transfers recorded.");
            }
            for t in transfers {
                println!(
                    "{}  {}  {} file(s)  {}",
                    t.timestamp,
                    t.direction,
                    t.files,
                    indicatif::HumanBytes(t.bytes)
                );
            }
            Ok(())
        }
        Command::Devices { timeout } => {
            let devices =
                tokio::task::spawn_blocking(move || teleport_state::discover(timeout)).await??;
            if devices.is_empty() {
                println!("No Teleport announcements found.");
            }
            for d in devices {
                let addresses = d
                    .addresses
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                println!("{}  {}  {}", d.id, d.port, addresses);
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_user_limits_and_bounds() {
        assert_eq!(parse_limit("50MB").unwrap(), 50_000_000);
        assert_eq!(parse_limit("16MiB/s").unwrap(), 16 << 20);
        assert!(parse_limit("0B").is_err());
        assert!(parse_limit("18446744073709551615GB").is_err());
        assert!(parse_expiry("2d").is_err());
        assert!(single_name("../foo").is_err());
        assert!(single_name("a\\b").is_err());
        assert!(single_name("report.pdf").is_ok());
    }
}
