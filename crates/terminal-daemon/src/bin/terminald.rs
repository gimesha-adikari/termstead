#![forbid(unsafe_code)]

use std::path::PathBuf;

use clap::Parser;
use terminal_daemon::{Daemon, default_socket_path};

#[derive(Debug, Parser)]
#[command(name = "terminald", about = "Termstead terminal daemon")]
struct Args {
    /// Unix socket path. Defaults to $XDG_RUNTIME_DIR/termstead/daemon.sock.
    #[arg(long, value_name = "PATH")]
    socket: Option<PathBuf>,
}

fn main() {
    let args = Args::parse();
    let socket = args.socket.unwrap_or_else(default_socket_path);
    if let Err(error) = Daemon::new().serve(&socket) {
        eprintln!("terminald: {error}");
        std::process::exit(1);
    }
}
