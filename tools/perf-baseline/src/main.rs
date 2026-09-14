#![forbid(unsafe_code)]

//! Linux-only, process-level measurements for the current Termstead architecture.
//!
//! This tool intentionally lives outside the daemon. It starts optimized binaries, drives them
//! over the real Unix-socket protocol, and reads Linux process counters. It is a baseline tool,
//! not production telemetry.

use std::error::Error;
use std::fs;
use std::io;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clap::Parser;
use terminal_core::{
    AcquireControlRequest, AttachSessionRequest, CreateSessionRequest, DeltaSyncResponse,
    DetachSessionRequest, GridSize, ListSessionsRequest, ListSessionsResponse,
    ReleaseControlRequest, RequestDeltasRequest, Revision, SessionId, SnapshotRequest,
    TextInputRequest,
};
use terminal_ipc::{Client, MessageKind, encode_body, read_frame, write_message};

type BoxError = Box<dyn Error + Send + Sync + 'static>;
type Result<T> = std::result::Result<T, BoxError>;

const SESSION_COUNTS: [usize; 5] = [0, 1, 5, 10, 20];
const DEFAULT_SAMPLE_COUNT: usize = 5;
const DEFAULT_SOAK_SECONDS: u64 = 3;
const EXTENDED_SOAK_SECONDS: u64 = 10 * 60;
const WARMUP: Duration = Duration::from_millis(300);
const OUTPUT_BYTES: usize = 512 * 1024;

#[derive(Debug, Parser)]
#[command(
    name = "termstead-perf",
    about = "Termstead Linux performance baseline harness"
)]
struct Args {
    /// Optimized terminald binary to measure.
    #[arg(long, default_value = "target/release/terminald")]
    daemon: PathBuf,

    /// Deterministic output helper used by throughput and flood workloads.
    #[arg(long)]
    output_helper: Option<PathBuf>,

    /// Samples used for process/resource summaries.
    #[arg(long, default_value_t = DEFAULT_SAMPLE_COUNT)]
    samples: usize,

    /// CPU measurement interval in seconds.
    #[arg(long, default_value_t = 1)]
    cpu_seconds: u64,

    /// Run the longer bounded soak instead of the short default soak.
    #[arg(long)]
    extended: bool,

    /// Skip the bounded stress suite when only the baseline measurements are desired.
    #[arg(long)]
    no_stress: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct MemorySample {
    rss_kib: u64,
    pss_kib: u64,
    private_clean_kib: u64,
    private_dirty_kib: u64,
    shared_clean_kib: u64,
    shared_dirty_kib: u64,
    anonymous_kib: u64,
    swap_kib: u64,
}

impl std::ops::AddAssign for MemorySample {
    fn add_assign(&mut self, other: Self) {
        self.rss_kib += other.rss_kib;
        self.pss_kib += other.pss_kib;
        self.private_clean_kib += other.private_clean_kib;
        self.private_dirty_kib += other.private_dirty_kib;
        self.shared_clean_kib += other.shared_clean_kib;
        self.shared_dirty_kib += other.shared_dirty_kib;
        self.anonymous_kib += other.anonymous_kib;
        self.swap_kib += other.swap_kib;
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct ProcessSample {
    memory: MemorySample,
    cpu_ticks: u64,
    threads: usize,
    fds: usize,
}

#[derive(Clone, Copy, Debug, Default)]
struct MemorySummary {
    rss_kib: u64,
    pss_kib: u64,
    private_clean_kib: u64,
    private_dirty_kib: u64,
    shared_clean_kib: u64,
    shared_dirty_kib: u64,
    anonymous_kib: u64,
    swap_kib: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct ResourceSummary {
    memory: MemorySummary,
    threads: usize,
    fds: usize,
}

#[derive(Debug)]
struct DaemonProcess {
    child: Child,
    socket: PathBuf,
}

impl DaemonProcess {
    fn start(daemon: &Path) -> Result<Self> {
        let unique = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let socket = std::env::temp_dir().join(format!(
            "termstead-perf-{}-{unique}.sock",
            std::process::id()
        ));
        let child = Command::new(daemon)
            .arg("--socket")
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let mut process = Self { child, socket };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if process.socket.exists() && Client::connect(&process.socket).is_ok() {
                return Ok(process);
            }
            if process.child.try_wait()?.is_some() {
                return Err(format!(
                    "terminald exited before serving {}",
                    process.socket.display()
                )
                .into());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "terminald did not become ready at {}",
                    process.socket.display()
                )
                .into());
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn client(&self) -> Result<Client> {
        Ok(Client::connect(&self.socket)?)
    }
}

impl Drop for DaemonProcess {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        let _ = fs::remove_file(&self.socket);
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    if args.samples == 0 {
        return Err("--samples must be at least 1".into());
    }
    if !args.daemon.exists() {
        return Err(format!("daemon binary does not exist: {}", args.daemon.display()).into());
    }
    let output_helper = args.output_helper.clone().unwrap_or_else(|| {
        args.daemon
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("termstead-output")
    });
    if !output_helper.exists() {
        return Err(format!("output helper does not exist: {}", output_helper.display()).into());
    }

    print_header(&args, &output_helper);
    measure_startup(&args.daemon, args.samples)?;
    measure_memory_scaling(&args.daemon, args.samples)?;
    measure_cpu_scaling(&args.daemon, args.cpu_seconds)?;
    measure_session_creation(&args.daemon, args.samples)?;
    measure_snapshot_latency(&args.daemon, args.samples)?;
    measure_delta_latency(&args.daemon, args.samples, &output_helper)?;
    measure_throughput(&args.daemon, &output_helper)?;
    measure_fairness(&args.daemon, &output_helper)?;
    measure_output_memory(&args.daemon, &output_helper)?;

    if !args.no_stress {
        run_stress_suite(
            &args.daemon,
            &output_helper,
            if args.extended {
                EXTENDED_SOAK_SECONDS
            } else {
                DEFAULT_SOAK_SECONDS
            },
            args.extended,
        )?;
    }

    println!("\nBaseline complete. Resource figures are informational and machine-sensitive.");
    Ok(())
}

fn print_header(args: &Args, output_helper: &Path) {
    println!("Termstead Performance Baseline");
    println!("  daemon: {}", args.daemon.display());
    println!("  output helper: {}", output_helper.display());
    println!("  samples: {}", args.samples);
    println!(
        "  mode: {}",
        if args.extended { "extended" } else { "default" }
    );
    println!("\nEnvironment");
    println!("  kernel: {}", command_output("uname", &["-sr"]));
    println!("  rustc: {}", command_output("rustc", &["--version"]));
    println!("  cargo: {}", command_output("cargo", &["--version"]));
    println!("  cpu: {}", cpu_model());
    println!("  logical cpus: {}", command_output("nproc", &[]));
    println!("  memory total: {}", memory_total());
}

fn command_output(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "unavailable".to_owned())
}

fn cpu_model() -> String {
    fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|contents| {
            contents.lines().find_map(|line| {
                line.strip_prefix("model name")
                    .and_then(|value| value.split_once(':'))
                    .map(|(_, value)| value.trim().to_owned())
            })
        })
        .unwrap_or_else(|| "unavailable".to_owned())
}

fn memory_total() -> String {
    fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|contents| {
            contents.lines().find_map(|line| {
                line.strip_prefix("MemTotal:")
                    .map(str::trim)
                    .map(str::to_owned)
            })
        })
        .unwrap_or_else(|| "unavailable".to_owned())
}

fn measure_startup(daemon: &Path, samples: usize) -> Result<()> {
    let mut timings = Vec::with_capacity(samples);
    for _ in 0..samples {
        let start = Instant::now();
        let process = DaemonProcess::start(daemon)?;
        timings.push(start.elapsed().as_secs_f64() * 1000.0);
        drop(process);
    }
    println!(
        "\nDaemon startup to successful handshake: {}",
        format_latency(&timings)
    );
    Ok(())
}

fn measure_memory_scaling(daemon: &Path, samples: usize) -> Result<()> {
    println!("\nDaemon memory and detached idle-session scaling (KiB)");
    println!("  sessions | RSS median | PSS median | shell RSS | threads | fds");
    let mut baseline_rss = None;
    for count in SESSION_COUNTS {
        let process = DaemonProcess::start(daemon)?;
        for _ in 0..count {
            create_session(&process)?;
        }
        thread::sleep(WARMUP);
        let samples = sample_process(process.pid(), samples, Duration::from_millis(50))?;
        let summary = summarize(&samples);
        let child_memory = child_memory(process.pid());
        if count == 0 {
            baseline_rss = Some(summary.memory.rss_kib);
        }
        println!(
            "  {:>8} | {:>10} | {:>10} | {:>9} | {:>7} | {:>3}",
            count,
            summary.memory.rss_kib,
            summary.memory.pss_kib,
            child_memory.rss_kib,
            summary.threads,
            summary.fds
        );
        println!(
            "             Pclean/Pdirty {} / {} KiB, Sclean/Sdirty {} / {} KiB, anon {}, swap {} KiB",
            summary.memory.private_clean_kib,
            summary.memory.private_dirty_kib,
            summary.memory.shared_clean_kib,
            summary.memory.shared_dirty_kib,
            summary.memory.anonymous_kib,
            summary.memory.swap_kib
        );
        if count > 0 {
            if let Some(base) = baseline_rss {
                println!(
                    "             daemon RSS increase vs 0 sessions: {} KiB ({:.2} MiB/session)",
                    summary.memory.rss_kib.saturating_sub(base),
                    (summary.memory.rss_kib.saturating_sub(base) as f64 / count as f64) / 1024.0
                );
            }
        }
    }
    Ok(())
}

fn measure_cpu_scaling(daemon: &Path, interval_seconds: u64) -> Result<()> {
    let interval = Duration::from_secs(interval_seconds.max(1));
    let ticks_per_second = clock_ticks_per_second();
    println!(
        "\nIdle daemon CPU over {:.1}s (process CPU percentage)",
        interval.as_secs_f64()
    );
    println!("  sessions | cpu % | threads | fds | raw ticks");
    for count in [0, 1, 10, 20] {
        let process = DaemonProcess::start(daemon)?;
        for _ in 0..count {
            create_session(&process)?;
        }
        thread::sleep(WARMUP);
        let before = read_process(process.pid())?;
        let started = Instant::now();
        thread::sleep(interval);
        let after = read_process(process.pid())?;
        let elapsed = started.elapsed().as_secs_f64();
        let cpu_ticks = after.cpu_ticks.saturating_sub(before.cpu_ticks);
        let cpu_display = format_cpu_usage(cpu_ticks, elapsed, ticks_per_second);
        println!(
            "  {:>8} | {:>8} | {:>7} | {:>3} | {:>9}",
            count, cpu_display, after.threads, after.fds, cpu_ticks
        );
    }
    Ok(())
}

fn measure_session_creation(daemon: &Path, samples: usize) -> Result<()> {
    let process = DaemonProcess::start(daemon)?;
    let mut timings = Vec::with_capacity(samples);
    let mut client = process.client()?;
    for _ in 0..samples {
        let started = Instant::now();
        let _: terminal_core::CreateSessionResponse = client.request(
            MessageKind::CreateSessionRequest,
            MessageKind::CreateSessionResponse,
            &default_create_request(),
        )?;
        timings.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    println!(
        "\nSession creation response latency: {}",
        format_latency(&timings)
    );
    Ok(())
}

fn measure_snapshot_latency(daemon: &Path, samples: usize) -> Result<()> {
    let process = DaemonProcess::start(daemon)?;
    let session_id = create_session(&process)?;
    let mut client = process.client()?;
    let attachment_id = attach(&mut client, session_id)?;
    acquire(&mut client, session_id, attachment_id)?;
    println!("\nSnapshot request latency (complete response)");
    for (columns, rows) in [(80, 24), (160, 50), (240, 70)] {
        resize(
            &mut client,
            session_id,
            attachment_id,
            GridSize::new(columns, rows),
        )?;
        let mut timings = Vec::with_capacity(samples);
        let mut encoded_size = 0;
        for _ in 0..samples {
            let started = Instant::now();
            let snapshot: terminal_core::SnapshotResponse = client.request(
                MessageKind::SnapshotRequest,
                MessageKind::SnapshotResponse,
                &SnapshotRequest {
                    session_id,
                    attachment_id,
                },
            )?;
            timings.push(started.elapsed().as_secs_f64() * 1000.0);
            encoded_size = encode_body(&snapshot)?.len();
        }
        println!(
            "  {:>3}x{:<3}: {} | encoded median sample size: {} bytes",
            columns,
            rows,
            format_latency(&timings),
            encoded_size
        );
    }
    detach(&mut client, session_id, attachment_id)?;
    Ok(())
}

fn measure_delta_latency(daemon: &Path, samples: usize, output_helper: &Path) -> Result<()> {
    let process = DaemonProcess::start(daemon)?;
    let session_id = create_session(&process)?;
    let mut client = process.client()?;
    let attachment_id = attach(&mut client, session_id)?;
    acquire(&mut client, session_id, attachment_id)?;
    let initial = snapshot(&mut client, session_id, attachment_id)?;
    let current_revision = initial.revision;

    let mut current_timings = Vec::with_capacity(samples);
    for _ in 0..samples {
        let started = Instant::now();
        let response = request_deltas(&mut client, session_id, attachment_id, current_revision)?;
        let _ = encode_body(&response)?;
        current_timings.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    println!("\nDelta request latency");
    println!("  already current: {}", format_latency(&current_timings));

    let marker = format!("TERMSTEAD_DELTA_{}", unique_suffix());
    send_text(
        &mut client,
        session_id,
        attachment_id,
        &format!("printf '{marker}\\n'\n"),
    )?;
    let one_started = Instant::now();
    let one = wait_for_deltas(&mut client, session_id, attachment_id, current_revision)?;
    let one_elapsed = one_started.elapsed().as_secs_f64() * 1000.0;
    println!(
        "  one available chain: {:.3} ms, {} bytes",
        one_elapsed,
        encode_body(&one)?.len()
    );

    let base = match one {
        DeltaSyncResponse::Deltas {
            current_revision, ..
        } => current_revision,
        DeltaSyncResponse::SnapshotRequired { .. } => current_revision,
    };
    let command = format!(
        "{} --bytes 32768 --mode ascii; printf 'TERMSTEAD_DELTA_BURST\\n'\n",
        shell_quote(output_helper)
    );
    send_text(&mut client, session_id, attachment_id, &command)?;
    let burst = wait_for_deltas(&mut client, session_id, attachment_id, base)?;
    println!("  burst chain: {} bytes", encode_body(&burst)?.len());

    for count in [10_usize, 100] {
        let chain_base = snapshot(&mut client, session_id, attachment_id)?.revision;
        let mut known_revision = chain_base;
        for index in 0..count {
            send_text(
                &mut client,
                session_id,
                attachment_id,
                &format!("printf 'chain{count}_{index}\\n'\n"),
            )?;
            let response = wait_for_deltas(&mut client, session_id, attachment_id, known_revision)?;
            match response {
                DeltaSyncResponse::Deltas {
                    current_revision, ..
                } => known_revision = current_revision,
                DeltaSyncResponse::SnapshotRequired { .. } => {
                    return Err(format!("journal evicted a {count}-delta chain").into());
                }
            }
        }
        let started = Instant::now();
        let response = request_deltas(&mut client, session_id, attachment_id, chain_base)?;
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        let delta_count = match &response {
            DeltaSyncResponse::Deltas { deltas, .. } => deltas.len(),
            DeltaSyncResponse::SnapshotRequired { .. } => 0,
        };
        println!(
            "  {count} output updates -> {delta_count} available deltas: {:.3} ms, {} bytes",
            elapsed,
            encode_body(&response)?.len()
        );
    }

    // Exercise the eviction response with a bounded workload. Each command is small and the
    // shell/session remain the same; the request result is intentionally not used as authority
    // until the final SnapshotRequired response.
    let eviction_base = snapshot(&mut client, session_id, attachment_id)?.revision;
    let mut known_revision = eviction_base;
    for index in 0..270 {
        send_text(
            &mut client,
            session_id,
            attachment_id,
            &format!("printf 'd{index}\\n'\n"),
        )?;
        let response = wait_for_deltas(&mut client, session_id, attachment_id, known_revision)?;
        match response {
            DeltaSyncResponse::Deltas {
                current_revision, ..
            } => known_revision = current_revision,
            DeltaSyncResponse::SnapshotRequired { .. } => {
                return Err("journal evicted the current revision during the bounded chain".into());
            }
        }
    }
    let eviction = request_deltas(&mut client, session_id, attachment_id, eviction_base)?;
    println!(
        "  after journal pressure: {}",
        delta_response_kind(&eviction)
    );
    detach(&mut client, session_id, attachment_id)?;
    Ok(())
}

fn measure_throughput(daemon: &Path, output_helper: &Path) -> Result<()> {
    println!(
        "\nPTY/parser throughput to a visible marker ({} bytes requested)",
        OUTPUT_BYTES
    );
    for mode in ["ascii", "ansi", "unicode", "long"] {
        let process = DaemonProcess::start(daemon)?;
        let session_id = create_session(&process)?;
        let mut client = process.client()?;
        let attachment_id = attach(&mut client, session_id)?;
        acquire(&mut client, session_id, attachment_id)?;
        let marker = format!("TERMSTEAD_THROUGHPUT_{}", unique_suffix());
        let command = format!(
            "{} --bytes {} --mode {mode}; printf '\\n{marker}\\n'\n",
            shell_quote(output_helper),
            OUTPUT_BYTES
        );
        let started = Instant::now();
        send_text(&mut client, session_id, attachment_id, &command)?;
        wait_for_marker(
            &mut client,
            session_id,
            attachment_id,
            &marker,
            Duration::from_secs(10),
        )?;
        let elapsed = started.elapsed().as_secs_f64();
        println!(
            "  {mode:>7}: {:>8.3} ms, {:>8.2} MiB/s",
            elapsed * 1000.0,
            OUTPUT_BYTES as f64 / elapsed / 1024.0 / 1024.0
        );
        detach(&mut client, session_id, attachment_id)?;
    }
    Ok(())
}

fn measure_fairness(daemon: &Path, output_helper: &Path) -> Result<()> {
    let process = DaemonProcess::start(daemon)?;
    let flood_session = create_session(&process)?;
    let interactive_session = create_session(&process)?;
    let mut interactive = process.client()?;
    let interactive_attachment = attach(&mut interactive, interactive_session)?;
    acquire(
        &mut interactive,
        interactive_session,
        interactive_attachment,
    )?;

    let mut baseline = Vec::new();
    for trial in 0..5 {
        baseline.push(interactive_marker_latency(
            &mut interactive,
            interactive_session,
            interactive_attachment,
            &format!("TERMSTEAD_FAIR_BASE_{trial}_{}", unique_suffix()),
        )?);
    }

    let mut flooded = Vec::new();
    for trial in 0..5 {
        let mut flood = process.client()?;
        let flood_attachment = attach(&mut flood, flood_session)?;
        acquire(&mut flood, flood_session, flood_attachment)?;
        send_text(
            &mut flood,
            flood_session,
            flood_attachment,
            &format!(
                "{} --bytes {} --mode ansi\n",
                shell_quote(output_helper),
                OUTPUT_BYTES * 4
            ),
        )?;
        drop(flood);
        flooded.push(interactive_marker_latency(
            &mut interactive,
            interactive_session,
            interactive_attachment,
            &format!("TERMSTEAD_FAIR_FLOOD_{trial}_{}", unique_suffix()),
        )?);
    }
    println!("\nInteractive fairness while another session floods its PTY");
    println!("  input-to-state baseline: {}", format_latency(&baseline));
    println!("  no flood: {}", format_latency(&baseline));
    println!("  with flood: {}", format_latency(&flooded));
    println!(
        "  degradation: {:.2}x p95",
        percentile(&flooded, 0.95) / percentile(&baseline, 0.95).max(0.001)
    );
    detach(
        &mut interactive,
        interactive_session,
        interactive_attachment,
    )?;
    Ok(())
}

fn measure_output_memory(daemon: &Path, output_helper: &Path) -> Result<()> {
    let process = DaemonProcess::start(daemon)?;
    let session_id = create_session(&process)?;
    let before = read_process(process.pid())?;
    let mut client = process.client()?;
    let attachment_id = attach(&mut client, session_id)?;
    acquire(&mut client, session_id, attachment_id)?;
    let marker = format!("TERMSTEAD_MEMORY_{}", unique_suffix());
    send_text(
        &mut client,
        session_id,
        attachment_id,
        &format!(
            "{} --bytes {} --mode unicode; printf '\\n{marker}\\n'\n",
            shell_quote(output_helper),
            OUTPUT_BYTES * 8
        ),
    )?;
    drop(client);
    let mut observer = process.client()?;
    let observer_attachment = attach(&mut observer, session_id)?;
    wait_for_marker(
        &mut observer,
        session_id,
        observer_attachment,
        &marker,
        Duration::from_secs(20),
    )?;
    thread::sleep(WARMUP);
    let after = read_process(process.pid())?;
    println!("\nDetached output bounded-memory sample");
    println!(
        "  daemon RSS before/after: {} / {} KiB",
        before.memory.rss_kib, after.memory.rss_kib
    );
    println!(
        "  daemon PSS before/after: {} / {} KiB",
        before.memory.pss_kib, after.memory.pss_kib
    );
    detach(&mut observer, session_id, observer_attachment)?;
    Ok(())
}

fn run_stress_suite(
    daemon: &Path,
    output_helper: &Path,
    soak_seconds: u64,
    extended: bool,
) -> Result<()> {
    println!(
        "\nReliability stress suite (bounded; {}s soak)",
        soak_seconds
    );
    run_session_churn(daemon, 100)?;
    run_attachment_churn(daemon, 100)?;
    run_resize_storm(daemon)?;
    run_malformed_clients(daemon, 100)?;
    run_soak(daemon, output_helper, soak_seconds, extended)?;
    Ok(())
}

fn run_session_churn(daemon: &Path, cycles: usize) -> Result<()> {
    let process = DaemonProcess::start(daemon)?;
    let before = read_process(process.pid())?;
    for cycle in 0..cycles {
        let session_id = create_session(&process)?;
        let mut client = process.client()?;
        let attachment_id = attach(&mut client, session_id)?;
        acquire(&mut client, session_id, attachment_id)?;
        send_text(
            &mut client,
            session_id,
            attachment_id,
            &format!("printf 'TERMSTEAD_CHURN_{cycle}\\n'; exit\n"),
        )?;
        detach(&mut client, session_id, attachment_id)?;
    }
    thread::sleep(WARMUP);
    let after = read_process(process.pid())?;
    println!(
        "  session churn: {} cycles, threads {} -> {}, fds {} -> {}, direct children {}",
        cycles,
        before.threads,
        after.threads,
        before.fds,
        after.fds,
        direct_children(process.pid()).len()
    );
    Ok(())
}

fn run_attachment_churn(daemon: &Path, cycles: usize) -> Result<()> {
    let process = DaemonProcess::start(daemon)?;
    let session_id = create_session(&process)?;
    let before = read_process(process.pid())?;
    for cycle in 0..cycles {
        let mut client = process.client()?;
        let attachment_id = attach(&mut client, session_id)?;
        acquire(&mut client, session_id, attachment_id)?;
        send_text(
            &mut client,
            session_id,
            attachment_id,
            &format!("printf 'TERMSTEAD_ATTACHMENT_{cycle}\\n'\n"),
        )?;
        release(&mut client, session_id, attachment_id)?;
        detach(&mut client, session_id, attachment_id)?;
    }
    let after = read_process(process.pid())?;
    println!(
        "  attachment churn: {} cycles, threads {} -> {}, fds {} -> {}",
        cycles, before.threads, after.threads, before.fds, after.fds
    );
    Ok(())
}

fn run_resize_storm(daemon: &Path) -> Result<()> {
    let process = DaemonProcess::start(daemon)?;
    let session_id = create_session(&process)?;
    let mut client = process.client()?;
    let attachment_id = attach(&mut client, session_id)?;
    acquire(&mut client, session_id, attachment_id)?;
    let sizes = [
        GridSize::new(80, 24),
        GridSize::new(120, 40),
        GridSize::new(160, 50),
        GridSize::new(100, 30),
        GridSize::new(80, 24),
    ];
    let started = Instant::now();
    for cycle in 0..20 {
        resize(
            &mut client,
            session_id,
            attachment_id,
            sizes[cycle % sizes.len()],
        )?;
        send_text(
            &mut client,
            session_id,
            attachment_id,
            &format!("printf 'TERMSTEAD_RESIZE_{cycle}\\n'\n"),
        )?;
    }
    let final_snapshot = snapshot(&mut client, session_id, attachment_id)?;
    println!(
        "  resize storm: 20 cycles in {:.3} ms, final size {}x{}",
        started.elapsed().as_secs_f64() * 1000.0,
        final_snapshot.size.columns,
        final_snapshot.size.rows
    );
    detach(&mut client, session_id, attachment_id)?;
    Ok(())
}

fn run_malformed_clients(daemon: &Path, repetitions: usize) -> Result<()> {
    let process = DaemonProcess::start(daemon)?;
    for _ in 0..repetitions {
        let mut stream = UnixStream::connect(&process.socket)?;
        write_message(
            &mut stream,
            MessageKind::ListSessionsRequest,
            1,
            &ListSessionsRequest,
        )?;
        let _ = read_frame(&mut stream);
    }
    let mut client = process.client()?;
    let response: ListSessionsResponse = client.request(
        MessageKind::ListSessionsRequest,
        MessageKind::ListSessionsResponse,
        &ListSessionsRequest,
    )?;
    let sample = read_process(process.pid())?;
    println!(
        "  malformed clients: {} connections, daemon responsive with {} sessions, fds {}",
        repetitions,
        response.sessions.len(),
        sample.fds
    );
    Ok(())
}

fn run_soak(daemon: &Path, output_helper: &Path, seconds: u64, extended: bool) -> Result<()> {
    let process = DaemonProcess::start(daemon)?;
    let session_id = create_session(&process)?;
    let started = Instant::now();
    let deadline = started + Duration::from_secs(seconds);
    let baseline = read_process(process.pid())?;
    let mut minimum = baseline.memory.rss_kib;
    let mut maximum = baseline.memory.rss_kib;
    let mut iteration = 0;
    while Instant::now() < deadline {
        let mut client = process.client()?;
        let attachment_id = attach(&mut client, session_id)?;
        acquire(&mut client, session_id, attachment_id)?;
        resize(
            &mut client,
            session_id,
            attachment_id,
            if iteration % 2 == 0 {
                GridSize::new(80, 24)
            } else {
                GridSize::new(100, 30)
            },
        )?;
        send_text(
            &mut client,
            session_id,
            attachment_id,
            &format!(
                "{} --bytes 4096 --mode ascii; printf 'TERMSTEAD_SOAK_{iteration}\\n'\n",
                shell_quote(output_helper)
            ),
        )?;
        let _ = snapshot(&mut client, session_id, attachment_id)?;
        release(&mut client, session_id, attachment_id)?;
        detach(&mut client, session_id, attachment_id)?;
        let sample = read_process(process.pid())?;
        minimum = minimum.min(sample.memory.rss_kib);
        maximum = maximum.max(sample.memory.rss_kib);
        iteration += 1;
        thread::sleep(Duration::from_millis(if extended { 20 } else { 10 }));
    }
    let final_sample = read_process(process.pid())?;
    println!(
        "  soak: {} iterations, RSS baseline/final/max {} / {} / {} KiB, final fds {}, threads {}",
        iteration,
        baseline.memory.rss_kib,
        final_sample.memory.rss_kib,
        maximum,
        final_sample.fds,
        final_sample.threads
    );
    Ok(())
}

fn default_create_request() -> CreateSessionRequest {
    CreateSessionRequest {
        cwd: None,
        shell: Some(b"/bin/sh".to_vec()),
        argv: Vec::new(),
        size: GridSize::default(),
    }
}

fn create_session(process: &DaemonProcess) -> Result<SessionId> {
    let mut client = process.client()?;
    let response: terminal_core::CreateSessionResponse = client.request(
        MessageKind::CreateSessionRequest,
        MessageKind::CreateSessionResponse,
        &default_create_request(),
    )?;
    Ok(response.session_id)
}

fn attach(client: &mut Client, session_id: SessionId) -> Result<terminal_core::AttachmentId> {
    let response: terminal_core::AttachSessionResponse = client.request(
        MessageKind::AttachSessionRequest,
        MessageKind::AttachSessionResponse,
        &AttachSessionRequest { session_id },
    )?;
    Ok(response.attachment_id)
}

fn acquire(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
) -> Result<()> {
    let _: terminal_core::AcquireControlResponse = client.request(
        MessageKind::AcquireControlRequest,
        MessageKind::AcquireControlResponse,
        &AcquireControlRequest {
            session_id,
            attachment_id,
        },
    )?;
    Ok(())
}

fn release(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
) -> Result<()> {
    let _: terminal_core::ReleaseControlResponse = client.request(
        MessageKind::ReleaseControlRequest,
        MessageKind::ReleaseControlResponse,
        &ReleaseControlRequest {
            session_id,
            attachment_id,
        },
    )?;
    Ok(())
}

fn detach(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
) -> Result<()> {
    let _: terminal_core::DetachSessionResponse = client.request(
        MessageKind::DetachSessionRequest,
        MessageKind::DetachSessionResponse,
        &DetachSessionRequest {
            session_id,
            attachment_id,
        },
    )?;
    Ok(())
}

fn resize(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
    size: GridSize,
) -> Result<()> {
    let _: terminal_core::ResizeResponse = client.request(
        MessageKind::ResizeRequest,
        MessageKind::ResizeResponse,
        &terminal_core::ResizeRequest {
            session_id,
            attachment_id,
            size,
        },
    )?;
    Ok(())
}

fn send_text(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
    text: &str,
) -> Result<()> {
    let _: terminal_core::TextInputResponse = client.request(
        MessageKind::TextInputRequest,
        MessageKind::TextInputResponse,
        &TextInputRequest {
            session_id,
            attachment_id,
            text: text.to_owned(),
        },
    )?;
    Ok(())
}

fn snapshot(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
) -> Result<terminal_core::FullSnapshot> {
    let response: terminal_core::SnapshotResponse = client.request(
        MessageKind::SnapshotRequest,
        MessageKind::SnapshotResponse,
        &SnapshotRequest {
            session_id,
            attachment_id,
        },
    )?;
    Ok(response.snapshot)
}

fn request_deltas(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
    from_revision: Revision,
) -> Result<DeltaSyncResponse> {
    Ok(client.request(
        MessageKind::RequestDeltasRequest,
        MessageKind::RequestDeltasResponse,
        &RequestDeltasRequest {
            session_id,
            attachment_id,
            from_revision,
        },
    )?)
}

fn wait_for_deltas(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
    from_revision: Revision,
) -> Result<DeltaSyncResponse> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let response = request_deltas(client, session_id, attachment_id, from_revision)?;
        match &response {
            DeltaSyncResponse::Deltas {
                current_revision, ..
            } if *current_revision > from_revision => return Ok(response),
            DeltaSyncResponse::SnapshotRequired { .. } => return Ok(response),
            _ if Instant::now() < deadline => thread::yield_now(),
            _ => return Err("delta did not become available before timeout".into()),
        }
    }
}

fn wait_for_marker(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
    marker: &str,
    timeout: Duration,
) -> Result<terminal_core::FullSnapshot> {
    let deadline = Instant::now() + timeout;
    loop {
        let current = snapshot(client, session_id, attachment_id)?;
        if snapshot_text(&current).contains(marker) {
            return Ok(current);
        }
        if Instant::now() >= deadline {
            return Err(format!("marker {marker:?} was not visible before timeout").into());
        }
        // The snapshot request itself is the synchronization point. Yield instead of sleeping
        // on a fixed timer so the latency result is not quantized by a multi-millisecond poll.
        thread::yield_now();
    }
}

fn interactive_marker_latency(
    client: &mut Client,
    session_id: SessionId,
    attachment_id: terminal_core::AttachmentId,
    marker: &str,
) -> Result<f64> {
    let started = Instant::now();
    send_text(
        client,
        session_id,
        attachment_id,
        &format!("printf '{marker}\\n'\n"),
    )?;
    let _ = wait_for_marker(
        client,
        session_id,
        attachment_id,
        marker,
        Duration::from_secs(5),
    )?;
    Ok(started.elapsed().as_secs_f64() * 1000.0)
}

fn snapshot_text(snapshot: &terminal_core::FullSnapshot) -> String {
    let mut output = String::new();
    for (row_index, row) in snapshot.rows.iter().enumerate() {
        let mut line = String::new();
        for cell in row.iter().filter(|cell| cell.width != 0) {
            line.push(cell.base);
            line.extend(cell.zero_width.iter().copied());
        }
        while line.ends_with(' ') {
            line.pop();
        }
        output.push_str(&line);
        if row_index + 1 < snapshot.rows.len() {
            output.push('\n');
        }
    }
    output
}

fn sample_process(pid: u32, count: usize, spacing: Duration) -> Result<Vec<ProcessSample>> {
    let mut samples = Vec::with_capacity(count);
    for index in 0..count {
        if index > 0 {
            thread::sleep(spacing);
        }
        samples.push(read_process(pid)?);
    }
    Ok(samples)
}

fn read_process(pid: u32) -> io::Result<ProcessSample> {
    Ok(ProcessSample {
        memory: read_memory(pid)?,
        cpu_ticks: read_cpu_ticks(pid)?,
        threads: read_threads(pid)?,
        fds: fs::read_dir(format!("/proc/{pid}/fd"))?.count(),
    })
}

fn read_memory(pid: u32) -> io::Result<MemorySample> {
    let path = format!("/proc/{pid}/smaps_rollup");
    let contents = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return read_status_memory(pid);
        }
        Err(error) => return Err(error),
    };
    let mut memory = MemorySample::default();
    for line in contents.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value
            .split_whitespace()
            .next()
            .unwrap_or("0")
            .parse::<u64>()
            .unwrap_or(0);
        match key {
            "Rss" => memory.rss_kib = value,
            "Pss" => memory.pss_kib = value,
            "Private_Clean" => memory.private_clean_kib = value,
            "Private_Dirty" => memory.private_dirty_kib = value,
            "Shared_Clean" => memory.shared_clean_kib = value,
            "Shared_Dirty" => memory.shared_dirty_kib = value,
            "Anonymous" => memory.anonymous_kib = value,
            "Swap" => memory.swap_kib = value,
            _ => {}
        }
    }
    Ok(memory)
}

fn read_status_memory(pid: u32) -> io::Result<MemorySample> {
    let contents = fs::read_to_string(format!("/proc/{pid}/status"))?;
    let mut memory = MemorySample::default();
    for line in contents.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value
            .split_whitespace()
            .next()
            .unwrap_or("0")
            .parse::<u64>()
            .unwrap_or(0);
        match key {
            "VmRSS" => memory.rss_kib = value,
            "RssAnon" => memory.anonymous_kib = value,
            "VmSwap" => memory.swap_kib = value,
            _ => {}
        }
    }
    Ok(memory)
}

fn read_cpu_ticks(pid: u32) -> io::Result<u64> {
    let contents = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let end = contents
        .rfind(')')
        .ok_or_else(|| io::Error::other("invalid /proc stat"))?;
    let fields: Vec<_> = contents[end + 2..].split_whitespace().collect();
    let user = fields
        .get(11)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let system = fields
        .get(12)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    Ok(user + system)
}

fn read_threads(pid: u32) -> io::Result<usize> {
    let contents = fs::read_to_string(format!("/proc/{pid}/status"))?;
    if let Some(value) = contents
        .lines()
        .find_map(|line| line.strip_prefix("Threads:"))
    {
        return Ok(value.trim().parse::<usize>().unwrap_or(0));
    }
    Ok(fs::read_dir(format!("/proc/{pid}/task"))?.count())
}

fn child_memory(pid: u32) -> MemorySample {
    direct_children(pid)
        .into_iter()
        .filter_map(|child| read_memory(child).ok())
        .fold(MemorySample::default(), |mut total, value| {
            total += value;
            total
        })
}

fn direct_children(parent: u32) -> Vec<u32> {
    let mut children = Vec::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return children;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Ok(pid) = name.to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(status) = fs::read_to_string(entry.path().join("status")) else {
            continue;
        };
        let is_child = status
            .lines()
            .find_map(|line| line.strip_prefix("PPid:"))
            .and_then(|value| value.trim().parse::<u32>().ok())
            == Some(parent);
        if is_child {
            children.push(pid);
        }
    }
    children
}

fn summarize(samples: &[ProcessSample]) -> ResourceSummary {
    ResourceSummary {
        memory: MemorySummary {
            rss_kib: median(samples.iter().map(|sample| sample.memory.rss_kib).collect()),
            pss_kib: median(samples.iter().map(|sample| sample.memory.pss_kib).collect()),
            private_clean_kib: median(
                samples
                    .iter()
                    .map(|sample| sample.memory.private_clean_kib)
                    .collect(),
            ),
            private_dirty_kib: median(
                samples
                    .iter()
                    .map(|sample| sample.memory.private_dirty_kib)
                    .collect(),
            ),
            shared_clean_kib: median(
                samples
                    .iter()
                    .map(|sample| sample.memory.shared_clean_kib)
                    .collect(),
            ),
            shared_dirty_kib: median(
                samples
                    .iter()
                    .map(|sample| sample.memory.shared_dirty_kib)
                    .collect(),
            ),
            anonymous_kib: median(
                samples
                    .iter()
                    .map(|sample| sample.memory.anonymous_kib)
                    .collect(),
            ),
            swap_kib: median(
                samples
                    .iter()
                    .map(|sample| sample.memory.swap_kib)
                    .collect(),
            ),
        },
        threads: median(samples.iter().map(|sample| sample.threads as u64).collect()) as usize,
        fds: median(samples.iter().map(|sample| sample.fds as u64).collect()) as usize,
    }
}

fn median(mut values: Vec<u64>) -> u64 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    values[values.len() / 2]
}

fn format_latency(values: &[f64]) -> String {
    format!(
        "p50 {:.3} ms, p95 {:.3} ms, min {:.3}, max {:.3}",
        percentile(values, 0.50),
        percentile(values, 0.95),
        values.iter().copied().fold(f64::INFINITY, f64::min),
        values.iter().copied().fold(0.0, f64::max)
    )
}

fn percentile(values: &[f64], rank: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let index = ((sorted.len() - 1) as f64 * rank).ceil() as usize;
    sorted[index.min(sorted.len() - 1)]
}

fn format_cpu_usage(cpu_ticks: u64, elapsed_seconds: f64, ticks_per_second: f64) -> String {
    let resolution = 100.0 / (ticks_per_second * elapsed_seconds.max(f64::EPSILON));
    if cpu_ticks == 0 {
        format!("<{resolution:.3}%")
    } else {
        let cpu_percent = cpu_ticks as f64 / ticks_per_second / elapsed_seconds * 100.0;
        format!("{cpu_percent:.3}%")
    }
}

fn clock_ticks_per_second() -> f64 {
    command_output("getconf", &["CLK_TCK"])
        .parse::<f64>()
        .unwrap_or(100.0)
}

fn delta_response_kind(response: &DeltaSyncResponse) -> &'static str {
    match response {
        DeltaSyncResponse::Deltas { deltas, .. } => {
            if deltas.is_empty() {
                "deltas:empty"
            } else {
                "deltas:available"
            }
        }
        DeltaSyncResponse::SnapshotRequired { .. } => "snapshot-required",
    }
}

fn shell_quote(path: &Path) -> String {
    let value = path.to_string_lossy();
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn unique_suffix() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().to_string())
        .unwrap_or_else(|_| "0".to_owned())
}

#[cfg(test)]
mod tests {
    use super::format_cpu_usage;

    #[test]
    fn cpu_usage_reports_tick_resolution_instead_of_false_zero() {
        assert_eq!(format_cpu_usage(0, 1.0, 100.0), "<1.000%");
        assert_eq!(format_cpu_usage(1, 1.0, 100.0), "1.000%");
    }
}
