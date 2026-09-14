#![forbid(unsafe_code)]

use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use clap::Parser;

const MAX_PROBE_BYTES: usize = 64 * 1024;

#[derive(Debug, Parser)]
#[command(
    name = "termprobe",
    about = "Termstead PTY input probe used by integration tests"
)]
struct Args {
    #[arg(long)]
    bytes: usize,
    #[arg(long, default_value = "probe")]
    label: String,
    #[arg(long, default_value_t = 1_000)]
    timeout_ms: u64,
}

fn main() -> io::Result<()> {
    let args = Args::parse();
    if args.bytes > MAX_PROBE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("probe byte count exceeds {MAX_PROBE_BYTES}"),
        ));
    }
    let saved = stty(&["-g"])?;
    stty(&["raw", "-echo", "min", "0", "time", "1"])?;

    let deadline = Instant::now() + Duration::from_millis(args.timeout_ms);
    let mut input = io::stdin().lock();
    let mut bytes = Vec::with_capacity(args.bytes);
    let mut buffer = [0_u8; 256];
    while bytes.len() < args.bytes && Instant::now() < deadline {
        let count = input.read(&mut buffer)?;
        if count > 0 {
            bytes.extend_from_slice(&buffer[..count]);
        } else {
            thread::yield_now();
        }
    }

    let _ = stty(&[&saved]);
    let mut output = io::stdout().lock();
    write!(output, "PROBE[{label}]:", label = args.label)?;
    for byte in bytes {
        write!(output, "{byte:02x}")?;
    }
    writeln!(output)?;
    output.flush()
}

fn stty(arguments: &[&str]) -> io::Result<String> {
    let output = Command::new("stty")
        .args(arguments)
        .stdin(Stdio::inherit())
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "stty failed with status {}",
            output.status
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
