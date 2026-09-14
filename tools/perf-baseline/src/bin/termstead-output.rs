#![forbid(unsafe_code)]

use std::io::{self, Write};

use clap::{Parser, ValueEnum};

#[derive(Clone, Copy, Debug, ValueEnum)]
enum OutputMode {
    Ascii,
    Ansi,
    Unicode,
    Long,
}

#[derive(Debug, Parser)]
#[command(
    name = "termstead-output",
    about = "Deterministic Termstead PTY workload generator"
)]
struct Args {
    #[arg(long)]
    bytes: usize,

    #[arg(long, value_enum, default_value_t = OutputMode::Ascii)]
    mode: OutputMode,

    #[arg(long)]
    flush: bool,
}

fn main() -> io::Result<()> {
    let args = Args::parse();
    let pattern = match args.mode {
        OutputMode::Ascii => b"termstead ascii output\n".to_vec(),
        OutputMode::Ansi => b"\x1b[38;5;45mtermstead ansi output\x1b[0m\n".to_vec(),
        OutputMode::Unicode => "termstead unicode 界 e\u{301} output\n".as_bytes().to_vec(),
        OutputMode::Long => {
            let mut line = vec![b'L'; 240];
            line.push(b'\n');
            line
        }
    };
    let stdout = io::stdout();
    let mut output = io::BufWriter::new(stdout.lock());
    let mut written = 0_usize;
    while written < args.bytes {
        output.write_all(&pattern)?;
        written = written.saturating_add(pattern.len());
        if args.flush {
            output.flush()?;
        }
    }
    output.flush()
}
