#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::env;
use std::ffi::OsStr;
use std::ops::Range;
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::Parser;
use futures::StreamExt;
use gpui::{
    App, Application, Bounds, Context, ElementInputHandler, FocusHandle, KeyDownEvent, KeyUpEvent,
    ModifiersChangedEvent, MouseButton as GpuiMouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Point, Render, ScrollDelta, ScrollWheelEvent, Subscription, Timer,
    UTF16Selection, Window, WindowBounds, WindowOptions, canvas, div, prelude::*, px, rgb, size,
};
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use gpui::{ClipboardReadCancellation, ClipboardReadError, ClipboardReadOptions};
use terminal_core::{
    CellWire, ColorWire, CursorWire, FullSnapshot, GridSize, KeyInput, MouseButton, MouseButtons,
    MouseEventKind, MouseInput, RenderDelta, Revision, SessionId, SessionLifecycle, SessionSummary,
};
use termstead_terminal_render::{
    GridGeometry, KeyEventSample, KeyModifierSample, PaintStats, TerminalModel,
    TerminalRenderConfig, TerminalRenderer, cursor_rect, grid_size_for_viewport,
    key_input_from_sample,
};

mod commands;
mod session_hub;
mod shell;

#[cfg(unix)]
use std::os::unix::process::CommandExt;

mod vulkan_policy;
use commands::Direction;
use session_hub::SessionHubHandle as WorkerHandle;
use shell::{WindowShell, model::PaneId};
use vulkan_policy::{ExistingVulkanEnvironment, PolicyResolution};

const IPC_IO_TIMEOUT: Duration = Duration::from_millis(500);
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(60);
const CURSOR_BLINK_INTERVAL: Duration = Duration::from_millis(500);
const CLIPBOARD_TEST_TEXT: &str = "termstead clipboard viability";

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
struct ActiveClipboardRead {
    request_id: u64,
    cancellation: ClipboardReadCancellation,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BenchmarkMode {
    EmptyWindow,
    StaticTerminal,
    RealTerminal,
}

#[derive(Clone, Debug)]
struct BenchmarkConfig {
    mode: BenchmarkMode,
    sync_enabled: bool,
    cursor_blink_enabled: bool,
    counters: BenchmarkCounters,
}

impl BenchmarkConfig {
    fn from_args(args: &AppArgs) -> Result<Self, String> {
        if args.benchmark_empty_window && args.benchmark_static_terminal {
            return Err(
                "--benchmark-empty-window and --benchmark-static-terminal are mutually exclusive"
                    .to_owned(),
            );
        }

        let mode = if args.benchmark_empty_window {
            BenchmarkMode::EmptyWindow
        } else if args.benchmark_static_terminal {
            BenchmarkMode::StaticTerminal
        } else {
            BenchmarkMode::RealTerminal
        };
        let counters_requested = args.benchmark_instrumentation
            || args.benchmark_empty_window
            || args.benchmark_static_terminal
            || args.benchmark_disable_sync
            || args.benchmark_disable_cursor_blink
            || args.benchmark_force_cursor_blink
            || args.benchmark_measure_after_ms.is_some()
            || args.benchmark_rapid_resize
            || args.benchmark_tab_script.is_some();
        Ok(Self {
            mode,
            sync_enabled: !args.benchmark_disable_sync && mode != BenchmarkMode::StaticTerminal,
            cursor_blink_enabled: !args.benchmark_disable_cursor_blink
                && mode != BenchmarkMode::StaticTerminal,
            counters: counters_requested
                .then(BenchmarkCounters::enabled)
                .unwrap_or_default(),
        })
    }

    fn scenario_name(&self, rapid_resize: bool) -> &'static str {
        if rapid_resize {
            return "real-terminal-rapid-resize";
        }
        match (self.mode, self.sync_enabled, self.cursor_blink_enabled) {
            (BenchmarkMode::EmptyWindow, _, _) => "empty-window",
            (BenchmarkMode::StaticTerminal, _, _) => "static-terminal",
            (BenchmarkMode::RealTerminal, false, false) => "real-terminal-no-sync-no-blink",
            (BenchmarkMode::RealTerminal, false, true) => "real-terminal-cursor-only",
            (BenchmarkMode::RealTerminal, true, false) => "real-terminal-sync-only",
            (BenchmarkMode::RealTerminal, true, true) => "real-terminal-full",
        }
    }
}

#[derive(Debug, Default)]
struct BenchmarkCounterState {
    terminal_canvas_paints: AtomicU64,
    window_paints: AtomicU64,
    model_updates: AtomicU64,
    row_cache_rebuilds: AtomicU64,
    cursor_only_invalidations: AtomicU64,
    window_invalidations: AtomicU64,
    snapshot_applications: AtomicU64,
    delta_applications: AtomicU64,
    ipc_delta_requests: AtomicU64,
    snapshot_requests: AtomicU64,
    ipc_delta_responses: AtomicU64,
    ipc_ui_notifications: AtomicU64,
    ui_pump_wakes: AtomicU64,
    legacy_polling_ticks: AtomicU64,
    per_pane: Mutex<HashMap<PaneId, BenchmarkCounterSnapshot>>,
    measurement_baseline: Mutex<Option<BenchmarkCounterSnapshot>>,
    measurement_started_at: Mutex<Option<Instant>>,
}

#[derive(Clone, Copy, Debug, Default)]
struct BenchmarkCounterSnapshot {
    terminal_canvas_paints: u64,
    window_paints: u64,
    model_updates: u64,
    row_cache_rebuilds: u64,
    cursor_only_invalidations: u64,
    window_invalidations: u64,
    snapshot_applications: u64,
    delta_applications: u64,
    ipc_delta_requests: u64,
    snapshot_requests: u64,
    ipc_delta_responses: u64,
    ipc_ui_notifications: u64,
    ui_pump_wakes: u64,
    legacy_polling_ticks: u64,
}

impl BenchmarkCounterSnapshot {
    fn saturating_sub(self, baseline: Self) -> Self {
        Self {
            terminal_canvas_paints: self
                .terminal_canvas_paints
                .saturating_sub(baseline.terminal_canvas_paints),
            window_paints: self.window_paints.saturating_sub(baseline.window_paints),
            model_updates: self.model_updates.saturating_sub(baseline.model_updates),
            row_cache_rebuilds: self
                .row_cache_rebuilds
                .saturating_sub(baseline.row_cache_rebuilds),
            cursor_only_invalidations: self
                .cursor_only_invalidations
                .saturating_sub(baseline.cursor_only_invalidations),
            window_invalidations: self
                .window_invalidations
                .saturating_sub(baseline.window_invalidations),
            snapshot_applications: self
                .snapshot_applications
                .saturating_sub(baseline.snapshot_applications),
            delta_applications: self
                .delta_applications
                .saturating_sub(baseline.delta_applications),
            ipc_delta_requests: self
                .ipc_delta_requests
                .saturating_sub(baseline.ipc_delta_requests),
            snapshot_requests: self
                .snapshot_requests
                .saturating_sub(baseline.snapshot_requests),
            ipc_delta_responses: self
                .ipc_delta_responses
                .saturating_sub(baseline.ipc_delta_responses),
            ipc_ui_notifications: self
                .ipc_ui_notifications
                .saturating_sub(baseline.ipc_ui_notifications),
            ui_pump_wakes: self.ui_pump_wakes.saturating_sub(baseline.ui_pump_wakes),
            legacy_polling_ticks: self
                .legacy_polling_ticks
                .saturating_sub(baseline.legacy_polling_ticks),
        }
    }
}

#[derive(Clone, Debug, Default)]
struct BenchmarkCounters {
    state: Option<Arc<BenchmarkCounterState>>,
    pane_id: Option<PaneId>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TabAcceptanceMetrics {
    pub(crate) terminal_canvas_paints: u64,
    pub(crate) row_cache_rebuilds: u64,
    pub(crate) model_updates: u64,
    pub(crate) cursor_only_invalidations: u64,
    pub(crate) snapshot_applications: u64,
    pub(crate) delta_applications: u64,
    pub(crate) ipc_delta_requests: u64,
    pub(crate) snapshot_requests: u64,
    pub(crate) ipc_delta_responses: u64,
    pub(crate) ipc_ui_notifications: u64,
    pub(crate) ui_pump_wakes: u64,
}

impl BenchmarkCounters {
    fn enabled() -> Self {
        Self {
            state: Some(Arc::new(BenchmarkCounterState::default())),
            pane_id: None,
        }
    }

    fn is_enabled(&self) -> bool {
        self.state.is_some()
    }

    fn for_pane(&self, pane_id: PaneId) -> Self {
        Self {
            state: self.state.clone(),
            pane_id: Some(pane_id),
        }
    }

    pub(crate) fn pane_snapshot(&self, pane_id: PaneId) -> TabAcceptanceMetrics {
        let Some(state) = &self.state else {
            return TabAcceptanceMetrics::default();
        };
        let snapshot = state
            .per_pane
            .lock()
            .expect("benchmark per-pane counters mutex poisoned")
            .get(&pane_id)
            .copied()
            .unwrap_or_default();
        TabAcceptanceMetrics {
            terminal_canvas_paints: snapshot.terminal_canvas_paints,
            row_cache_rebuilds: snapshot.row_cache_rebuilds,
            model_updates: snapshot.model_updates,
            cursor_only_invalidations: snapshot.cursor_only_invalidations,
            snapshot_applications: snapshot.snapshot_applications,
            delta_applications: snapshot.delta_applications,
            ipc_delta_requests: snapshot.ipc_delta_requests,
            snapshot_requests: snapshot.snapshot_requests,
            ipc_delta_responses: snapshot.ipc_delta_responses,
            ipc_ui_notifications: snapshot.ipc_ui_notifications,
            ui_pump_wakes: snapshot.ui_pump_wakes,
        }
    }

    fn update_pane(&self, update: impl FnOnce(&mut BenchmarkCounterSnapshot)) {
        let (Some(state), Some(pane_id)) = (&self.state, self.pane_id) else {
            return;
        };
        let mut per_pane = state
            .per_pane
            .lock()
            .expect("benchmark per-pane counters mutex poisoned");
        update(per_pane.entry(pane_id).or_default());
    }

    fn inc(&self, counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }

    fn add(&self, counter: &AtomicU64, value: u64) {
        counter.fetch_add(value, Ordering::Relaxed);
    }

    fn terminal_canvas_paint(&self) {
        if let Some(state) = &self.state {
            self.inc(&state.terminal_canvas_paints);
            self.update_pane(|snapshot| snapshot.terminal_canvas_paints += 1);
        }
    }

    fn window_paint(&self) {
        if let Some(state) = &self.state {
            self.inc(&state.window_paints);
        }
    }

    fn model_update(&self) {
        if let Some(state) = &self.state {
            self.inc(&state.model_updates);
            self.update_pane(|snapshot| snapshot.model_updates += 1);
        }
    }

    fn row_cache_rebuilds(&self, rows: usize) {
        if let Some(state) = &self.state {
            self.add(&state.row_cache_rebuilds, rows as u64);
            self.update_pane(|snapshot| snapshot.row_cache_rebuilds += rows as u64);
        }
    }

    fn cursor_only_invalidation(&self) {
        if let Some(state) = &self.state {
            self.inc(&state.cursor_only_invalidations);
            self.update_pane(|snapshot| snapshot.cursor_only_invalidations += 1);
        }
    }

    fn window_invalidation(&self) {
        if let Some(state) = &self.state {
            self.inc(&state.window_invalidations);
        }
    }

    fn snapshot_application(&self) {
        if let Some(state) = &self.state {
            self.inc(&state.snapshot_applications);
            self.update_pane(|snapshot| snapshot.snapshot_applications += 1);
        }
    }

    fn delta_application(&self) {
        if let Some(state) = &self.state {
            self.inc(&state.delta_applications);
            self.update_pane(|snapshot| snapshot.delta_applications += 1);
        }
    }

    fn ipc_delta_request(&self) {
        if let Some(state) = &self.state {
            self.inc(&state.ipc_delta_requests);
            self.update_pane(|snapshot| snapshot.ipc_delta_requests += 1);
        }
    }

    fn snapshot_request(&self) {
        if let Some(state) = &self.state {
            self.inc(&state.snapshot_requests);
            self.update_pane(|snapshot| snapshot.snapshot_requests += 1);
        }
    }

    fn ipc_delta_response(&self) {
        if let Some(state) = &self.state {
            self.inc(&state.ipc_delta_responses);
            self.update_pane(|snapshot| snapshot.ipc_delta_responses += 1);
        }
    }

    fn ipc_ui_notification(&self) {
        if let Some(state) = &self.state {
            self.inc(&state.ipc_ui_notifications);
            self.update_pane(|snapshot| snapshot.ipc_ui_notifications += 1);
        }
    }

    fn ui_pump_wake(&self) {
        if let Some(state) = &self.state {
            self.inc(&state.ui_pump_wakes);
            self.update_pane(|snapshot| snapshot.ui_pump_wakes += 1);
        }
    }

    fn legacy_polling_tick(&self) {
        if let Some(state) = &self.state {
            self.inc(&state.legacy_polling_ticks);
        }
    }

    fn begin_measurement(&self) {
        let Some(state) = &self.state else {
            return;
        };
        let snapshot = state.snapshot();
        *state
            .measurement_baseline
            .lock()
            .expect("benchmark counter baseline mutex poisoned") = Some(snapshot);
        *state
            .measurement_started_at
            .lock()
            .expect("benchmark counter start mutex poisoned") = Some(Instant::now());
        eprintln!("TERMSTEAD_BENCHMARK_MEASUREMENT_START");
    }

    fn print_report(&self, scenario: &str, elapsed: Duration) {
        let Some(state) = &self.state else {
            return;
        };
        let baseline = state
            .measurement_baseline
            .lock()
            .expect("benchmark counter baseline mutex poisoned")
            .as_ref()
            .copied();
        let scope = if baseline.is_some() {
            "measurement"
        } else {
            "lifetime"
        };
        let values = state
            .snapshot()
            .saturating_sub(baseline.unwrap_or_default());
        let measured_elapsed = state
            .measurement_started_at
            .lock()
            .expect("benchmark counter start mutex poisoned")
            .map(|started| started.elapsed())
            .unwrap_or(elapsed);
        let seconds = measured_elapsed.as_secs_f64().max(f64::EPSILON);
        eprintln!(
            "TERMSTEAD_BENCHMARK_METRICS scope={scope} scenario={scenario} elapsed_s={seconds:.3} terminal_canvas_paints={} window_paints={} model_updates={} row_cache_rebuilds={} cursor_only_invalidations={} window_invalidations={} snapshot_applications={} delta_applications={} ipc_delta_requests={} snapshot_requests={} ipc_delta_responses={} ipc_ui_notifications={} ui_pump_wakes={} legacy_polling_ticks={} terminal_canvas_paints_per_s={:.3} row_cache_rebuilds_per_s={:.3} model_updates_per_s={:.3} ipc_delta_requests_per_s={:.3} ipc_delta_responses_per_s={:.3}",
            values.terminal_canvas_paints,
            values.window_paints,
            values.model_updates,
            values.row_cache_rebuilds,
            values.cursor_only_invalidations,
            values.window_invalidations,
            values.snapshot_applications,
            values.delta_applications,
            values.ipc_delta_requests,
            values.snapshot_requests,
            values.ipc_delta_responses,
            values.ipc_ui_notifications,
            values.ui_pump_wakes,
            values.legacy_polling_ticks,
            values.terminal_canvas_paints as f64 / seconds,
            values.row_cache_rebuilds as f64 / seconds,
            values.model_updates as f64 / seconds,
            values.ipc_delta_requests as f64 / seconds,
            values.ipc_delta_responses as f64 / seconds,
        );
    }
}

impl BenchmarkCounterState {
    fn snapshot(&self) -> BenchmarkCounterSnapshot {
        BenchmarkCounterSnapshot {
            terminal_canvas_paints: self.terminal_canvas_paints.load(Ordering::Relaxed),
            window_paints: self.window_paints.load(Ordering::Relaxed),
            model_updates: self.model_updates.load(Ordering::Relaxed),
            row_cache_rebuilds: self.row_cache_rebuilds.load(Ordering::Relaxed),
            cursor_only_invalidations: self.cursor_only_invalidations.load(Ordering::Relaxed),
            window_invalidations: self.window_invalidations.load(Ordering::Relaxed),
            snapshot_applications: self.snapshot_applications.load(Ordering::Relaxed),
            delta_applications: self.delta_applications.load(Ordering::Relaxed),
            ipc_delta_requests: self.ipc_delta_requests.load(Ordering::Relaxed),
            snapshot_requests: self.snapshot_requests.load(Ordering::Relaxed),
            ipc_delta_responses: self.ipc_delta_responses.load(Ordering::Relaxed),
            ipc_ui_notifications: self.ipc_ui_notifications.load(Ordering::Relaxed),
            ui_pump_wakes: self.ui_pump_wakes.load(Ordering::Relaxed),
            legacy_polling_ticks: self.legacy_polling_ticks.load(Ordering::Relaxed),
        }
    }
}

/// Start the minimal production terminal client.
pub fn run() -> Result<(), String> {
    let args = AppArgs::parse();
    apply_vulkan_policy(&args)?;
    if args.benchmark_vulkan_policy {
        return Ok(());
    }
    run_with_args(args)
}

#[derive(Clone, Debug, Parser)]
#[command(name = "termstead", about = "Termstead terminal client")]
pub struct AppArgs {
    /// Unix socket exposed by terminald.
    #[arg(long)]
    pub socket: Option<PathBuf>,
    /// Attach to an existing 32-character hexadecimal session id.
    #[arg(long, conflicts_with = "new")]
    pub session: Option<String>,
    /// Create a fresh daemon-owned session instead of reusing the first one.
    #[arg(long)]
    pub new: bool,
    /// Monospace font family used by the GPUI renderer.
    #[arg(long, default_value = "DejaVu Sans Mono")]
    pub font: String,
    /// Font size in logical pixels.
    #[arg(long, default_value_t = 14.0)]
    pub font_size: f32,
    /// Test-only bounded runtime useful for smoke/performance measurements.
    #[arg(long)]
    pub exit_after_ms: Option<u64>,
    /// Exercise the GPUI clipboard write and semantic PasteRequest path.
    #[arg(long)]
    pub clipboard_test: bool,
    /// Advanced Vulkan loader filter matching comma-separated driver-manifest filename
    /// globs, not GPU or device names; requires loader support. The value is passed
    /// unchanged to VK_LOADER_DRIVERS_SELECT before GPUI starts. No filter is the default.
    #[arg(long, value_name = "GLOBS")]
    pub vulkan_driver_select: Option<String>,
    /// Advanced Vulkan loader filter matching comma-separated driver-manifest filename
    /// globs, not GPU or device names; requires loader support. The value is passed
    /// unchanged to VK_LOADER_DRIVERS_DISABLE before GPUI starts. No filter is the default.
    #[arg(long, value_name = "GLOBS")]
    pub vulkan_driver_disable: Option<String>,
    /// Benchmark-only policy-resolution diagnostic; never initializes GPUI.
    #[arg(long, hide = true)]
    pub benchmark_vulkan_policy: bool,
    /// Benchmark-only empty GPUI window; never used by normal product startup.
    #[arg(long, hide = true)]
    pub benchmark_empty_window: bool,
    /// Benchmark-only static 80x24 terminal; no daemon or IPC is started.
    #[arg(long, hide = true)]
    pub benchmark_static_terminal: bool,
    /// Benchmark-only instrumentation for paint, model, timer, and IPC counters.
    #[arg(long, hide = true)]
    pub benchmark_instrumentation: bool,
    /// Benchmark-only real-terminal mode switch that disables delta polling.
    #[arg(long, hide = true)]
    pub benchmark_disable_sync: bool,
    /// Benchmark-only switch that disables cursor blink scheduling.
    #[arg(long, hide = true)]
    pub benchmark_disable_cursor_blink: bool,

    /// Benchmark-only switch that marks the authoritative initial cursor as blinking.
    #[arg(long, hide = true)]
    pub benchmark_force_cursor_blink: bool,
    /// Benchmark-only delay before logical and GPUI frame counters are reset.
    #[arg(long, hide = true)]
    pub benchmark_measure_after_ms: Option<u64>,
    /// Benchmark-only bounded sequence of 100 programmatic window resizes.
    #[arg(long, hide = true)]
    pub benchmark_rapid_resize: bool,
    /// Benchmark-only delayed paste trigger for external clipboard-owner acceptance.
    #[arg(long, hide = true)]
    pub benchmark_clipboard_paste_after_ms: Option<u64>,
    /// Benchmark-only repeated external paste trigger for resource acceptance.
    #[arg(long, hide = true)]
    pub benchmark_clipboard_paste_count: Option<u16>,
    /// Delay between benchmark-only repeated external paste requests.
    #[arg(long, hide = true, default_value_t = 50)]
    pub benchmark_clipboard_paste_interval_ms: u64,
    /// Acceptance-only finite AppCommand script for real multi-tab validation.
    #[arg(long, hide = true, value_name = "ACTIONS")]
    pub benchmark_tab_script: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum TabAcceptanceAction {
    NewTab,
    SplitRight,
    SplitDown,
    PaneNext,
    PanePrevious,
    PaneDirection(Direction),
    Resize(Direction),
    NextTab,
    PreviousTab,
    Paste,
    ClosePane,
    CloseIndex(usize),
    Send { index: usize, text: String },
    SendPane { index: usize, text: String },
    Wait(Duration),
    Dump(String),
    Exit,
}

pub(crate) fn parse_tab_acceptance_script(
    script: &str,
) -> Result<Vec<TabAcceptanceAction>, String> {
    script
        .split(',')
        .filter(|action| !action.trim().is_empty())
        .map(|raw| {
            let action = raw.trim();
            match action {
                "new" => Ok(TabAcceptanceAction::NewTab),
                "split-right" => Ok(TabAcceptanceAction::SplitRight),
                "split-down" => Ok(TabAcceptanceAction::SplitDown),
                "pane-next" => Ok(TabAcceptanceAction::PaneNext),
                "pane-prev" | "pane-previous" => Ok(TabAcceptanceAction::PanePrevious),
                "pane-left" => Ok(TabAcceptanceAction::PaneDirection(Direction::Left)),
                "pane-right" => Ok(TabAcceptanceAction::PaneDirection(Direction::Right)),
                "pane-up" => Ok(TabAcceptanceAction::PaneDirection(Direction::Up)),
                "pane-down" => Ok(TabAcceptanceAction::PaneDirection(Direction::Down)),
                "resize-left" => Ok(TabAcceptanceAction::Resize(Direction::Left)),
                "resize-right" => Ok(TabAcceptanceAction::Resize(Direction::Right)),
                "resize-up" => Ok(TabAcceptanceAction::Resize(Direction::Up)),
                "resize-down" => Ok(TabAcceptanceAction::Resize(Direction::Down)),
                "next" => Ok(TabAcceptanceAction::NextTab),
                "prev" | "previous" => Ok(TabAcceptanceAction::PreviousTab),
                "paste" => Ok(TabAcceptanceAction::Paste),
                "close" | "close-pane" => Ok(TabAcceptanceAction::ClosePane),
                "exit" => Ok(TabAcceptanceAction::Exit),
                _ if action == "dump" => Ok(TabAcceptanceAction::Dump("state".to_owned())),
                _ if action.starts_with("wait:") => action[5..]
                    .parse::<u64>()
                    .map(|millis| TabAcceptanceAction::Wait(Duration::from_millis(millis)))
                    .map_err(|_| format!("invalid tab acceptance wait action: {action:?}")),
                _ if action.starts_with("dump:") => {
                    let label = action[5..].trim();
                    if label.is_empty() {
                        Err(format!("empty tab acceptance dump label: {action:?}"))
                    } else {
                        Ok(TabAcceptanceAction::Dump(label.to_owned()))
                    }
                }
                _ if action.starts_with("close:") => action[6..]
                    .parse::<usize>()
                    .map(TabAcceptanceAction::CloseIndex)
                    .map_err(|_| format!("invalid tab acceptance close action: {action:?}")),
                _ if action.starts_with("send:") => {
                    let mut parts = action.splitn(3, ':');
                    let _ = parts.next();
                    let index = parts
                        .next()
                        .ok_or_else(|| {
                            format!("missing tab index in acceptance action: {action:?}")
                        })?
                        .parse::<usize>()
                        .map_err(|_| {
                            format!("invalid tab index in acceptance action: {action:?}")
                        })?;
                    let text = parts
                        .next()
                        .ok_or_else(|| format!("missing text in acceptance action: {action:?}"))?;
                    Ok(TabAcceptanceAction::Send {
                        index,
                        text: text.replace("\\n", "\n"),
                    })
                }
                _ if action.starts_with("send-pane:") => {
                    let mut parts = action.splitn(3, ':');
                    let _ = parts.next();
                    let index = parts
                        .next()
                        .ok_or_else(|| {
                            format!("missing pane index in acceptance action: {action:?}")
                        })?
                        .parse::<usize>()
                        .map_err(|_| {
                            format!("invalid pane index in acceptance action: {action:?}")
                        })?;
                    let text = parts
                        .next()
                        .ok_or_else(|| format!("missing text in acceptance action: {action:?}"))?;
                    Ok(TabAcceptanceAction::SendPane {
                        index,
                        text: text.replace("\\n", "\n"),
                    })
                }
                _ => Err(format!("unknown tab acceptance action: {action:?}")),
            }
        })
        .collect()
}

fn apply_vulkan_policy(args: &AppArgs) -> Result<(), String> {
    let existing = ExistingVulkanEnvironment::from_process();
    let physical_device_environment = ExistingVulkanEnvironment::physical_device_names();
    let internal_marker =
        env::var_os(vulkan_policy::INTERNAL_POLICY_MARKER).as_deref() == Some(OsStr::new("1"));
    let resolution = vulkan_policy::resolve(
        args.vulkan_driver_select.as_deref(),
        args.vulkan_driver_disable.as_deref(),
        existing,
        internal_marker,
    );
    if internal_marker {
        vulkan_policy::validate_applied_filter_environment(
            args.vulkan_driver_select.as_deref(),
            args.vulkan_driver_disable.as_deref(),
        )?;
    }

    if args.benchmark_instrumentation || args.benchmark_vulkan_policy {
        match &resolution {
            Ok(PolicyResolution::LaunchNormally) if internal_marker => eprintln!(
                "TERMSTEAD_VULKAN_POLICY action=continue_after_reexec marker=true loader_honored=unverified physical={} applied_select={} applied_disable={}",
                physical_device_environment.join(","),
                env::var("VK_LOADER_DRIVERS_SELECT").unwrap_or_else(|_| "<unset>".to_owned()),
                env::var("VK_LOADER_DRIVERS_DISABLE").unwrap_or_else(|_| "<unset>".to_owned()),
            ),
            Ok(PolicyResolution::LaunchNormally) => eprintln!(
                "TERMSTEAD_VULKAN_POLICY action=normal requested=false existing={} physical={} marker=false",
                existing.names().join(","),
                physical_device_environment.join(",")
            ),
            Ok(PolicyResolution::ReExec { select, disable }) => eprintln!(
                "TERMSTEAD_VULKAN_POLICY action=reexec requested=true existing={} physical={} marker=false loader_honored=unverified select={} disable={}",
                existing.names().join(","),
                physical_device_environment.join(","),
                select.as_deref().unwrap_or("<unset>"),
                disable.as_deref().unwrap_or("<unset>"),
            ),
            Err(error) => eprintln!(
                "TERMSTEAD_VULKAN_POLICY action=conflict requested=true existing={} physical={} marker={} error={error}",
                existing.names().join(","),
                physical_device_environment.join(","),
                internal_marker,
            ),
        }
    }

    let resolution = resolution?;
    if internal_marker {
        vulkan_policy::validate_select_candidates(
            args.vulkan_driver_select.as_deref(),
            args.vulkan_driver_disable.as_deref(),
        )?;
    }
    let PolicyResolution::ReExec { select, disable } = resolution else {
        return Ok(());
    };

    let executable = env::current_exe().map_err(|error| {
        format!("cannot locate the Termstead executable for Vulkan re-exec: {error}")
    })?;
    let mut command = Command::new(&executable);
    command.args(env::args_os().skip(1));
    command.env(vulkan_policy::INTERNAL_POLICY_MARKER, "1");
    if let Some(select) = select {
        command.env("VK_LOADER_DRIVERS_SELECT", select);
    }
    if let Some(disable) = disable {
        command.env("VK_LOADER_DRIVERS_DISABLE", disable);
    }

    #[cfg(unix)]
    {
        let error = command.exec();
        Err(format!(
            "cannot re-exec Termstead before GPUI/Vulkan initialization: {error}"
        ))
    }

    #[cfg(not(unix))]
    {
        let status = command.status().map_err(|error| {
            format!("cannot re-exec Termstead before GPUI/Vulkan initialization: {error}")
        })?;
        if status.success() {
            Ok(())
        } else {
            Err(format!(
                "Vulkan-filtered Termstead process exited unsuccessfully: {status}"
            ))
        }
    }
}

#[derive(Clone, Debug)]
enum WorkerCommand {
    Acknowledge(Revision),
    RequestSnapshot,
    CreateSession,
    CloseBinding,
    SetVisible(bool),
    Text(String),
    Key(KeyInput),
    Paste(String),
    Focus(bool),
    Mouse(MouseInput),
    Resize(GridSize),
    ListSessions {
        generation: u64,
    },
    AttachSession(SessionId),
    TerminateSession {
        session_id: SessionId,
        generation: u64,
    },
}

#[derive(Clone, Debug)]
enum WorkerUpdate {
    BindingReady {
        pane_id: PaneId,
        snapshot: FullSnapshot,
    },
    Snapshot {
        pane_id: PaneId,
        snapshot: FullSnapshot,
    },
    Deltas {
        pane_id: PaneId,
        deltas: Vec<RenderDelta>,
        current_revision: Revision,
    },
    Title {
        pane_id: PaneId,
        title: String,
    },
    Error {
        pane_id: PaneId,
        error: String,
    },
    BindingFailed {
        pane_id: PaneId,
        error: String,
    },
    Disconnected {
        pane_id: Option<PaneId>,
        error: String,
    },
    SessionList {
        generation: u64,
        sessions: Vec<SessionSummary>,
    },
    SessionTerminated {
        generation: u64,
        session_id: SessionId,
        lifecycle: SessionLifecycle,
        revision: Revision,
    },
    SessionActionFailed {
        generation: u64,
        session_id: Option<SessionId>,
        error: String,
    },
}

// The application retains this name at the view boundary while the actual
// implementation lives in the process-wide SessionHub module.
fn default_socket_path() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("termstead")
        .join("daemon.sock")
}

#[cfg(test)]
fn connection_error(socket: &Path, error: terminal_ipc::ClientError) -> String {
    format!(
        "cannot connect to terminald at {}: {error}. Start terminald first or pass --socket PATH",
        socket.display()
    )
}

struct ImeState {
    text: String,
    marked_range: Option<Range<usize>>,
    selected_range: Range<usize>,
}

impl Default for ImeState {
    fn default() -> Self {
        Self {
            text: String::new(),
            marked_range: None,
            selected_range: 0..0,
        }
    }
}

struct TermsteadView {
    model: TerminalModel,
    renderer: TerminalRenderer,
    worker: WorkerHandle,
    pane_id: PaneId,
    visible: bool,
    counters: BenchmarkCounters,
    cursor_blink_enabled: bool,
    focus: FocusHandle,
    ime: ImeState,
    locks: KeyModifierSample,
    buttons_down: MouseButtons,
    last_bounds: Option<Bounds<gpui::Pixels>>,
    pending_resize: Option<(GridSize, Instant)>,
    resize_wake_scheduled: bool,
    last_resize: Option<GridSize>,
    last_blink: Instant,
    cursor_wake_scheduled: bool,
    started: Instant,
    startup_reported: bool,
    status: Option<String>,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    next_clipboard_request_id: u64,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    active_clipboard_read: Option<ActiveClipboardRead>,
    _subscriptions: Vec<Subscription>,
    recent_paint_stats: VecDeque<PaintStats>,
}

impl TermsteadView {
    #[allow(clippy::too_many_arguments)]
    fn new(
        snapshot: FullSnapshot,
        worker: WorkerHandle,
        pane_id: PaneId,
        initially_visible: bool,
        initially_focused: bool,
        args: &AppArgs,
        benchmark: BenchmarkConfig,
        started: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Self, String> {
        let model = TerminalModel::from_snapshot(snapshot).map_err(|error| error.to_string())?;
        let focus = cx.focus_handle();
        let mut view = Self {
            model,
            renderer: TerminalRenderer::new(TerminalRenderConfig {
                font_family: args.font.clone(),
                font_size: args.font_size,
                ..Default::default()
            }),
            worker,
            pane_id,
            visible: initially_visible,
            counters: benchmark.counters.for_pane(pane_id),
            cursor_blink_enabled: benchmark.cursor_blink_enabled,
            focus,
            ime: ImeState::default(),
            locks: KeyModifierSample::default(),
            buttons_down: MouseButtons::empty(),
            last_bounds: None,
            pending_resize: None,
            resize_wake_scheduled: false,
            last_resize: None,
            last_blink: Instant::now(),
            cursor_wake_scheduled: false,
            started,
            startup_reported: false,
            status: None,
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            next_clipboard_request_id: 0,
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            active_clipboard_read: None,
            _subscriptions: Vec::new(),
            recent_paint_stats: VecDeque::with_capacity(16),
        };
        let focus_in = cx.on_focus_in(&view.focus, window, |this, _window, _cx| {
            this.worker.send(this.pane_id, WorkerCommand::Focus(true));
        });
        let blur = cx.on_blur(&view.focus, window, |this, _window, _cx| {
            this.worker.send(this.pane_id, WorkerCommand::Focus(false));
        });
        view._subscriptions.extend([focus_in, blur]);
        if initially_focused {
            view.focus.focus(window);
        }
        view.counters.snapshot_application();
        view.counters.model_update();
        if view.counters.is_enabled() {
            eprintln!(
                "TERMSTEAD_INITIAL_CURSOR row={} column={} shape={} visible={} blinking={}",
                view.model.cursor().row,
                view.model.cursor().column,
                view.model.cursor().shape,
                view.model.cursor().visible,
                view.model.cursor().blinking,
            );
        }
        view.worker.send(
            view.pane_id,
            WorkerCommand::Acknowledge(view.model.revision()),
        );
        Ok(view)
    }

    pub(crate) fn show(&mut self) {
        if self.visible {
            return;
        }
        self.visible = true;
        self.last_blink = Instant::now();
        self.worker
            .send(self.pane_id, WorkerCommand::SetVisible(true));
    }

    pub(crate) fn hide(&mut self) {
        if !self.visible {
            return;
        }
        self.visible = false;
        self.worker
            .send(self.pane_id, WorkerCommand::SetVisible(false));
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if let Some(active) = self.active_clipboard_read.take() {
            active.cancellation.cancel();
        }
        self.ime = ImeState::default();
    }

    pub(crate) fn focus_terminal(&mut self, window: &mut Window) {
        self.worker.send(self.pane_id, WorkerCommand::Focus(true));
        self.focus.focus(window);
    }

    pub(crate) fn blur_terminal(&mut self) {
        self.worker.send(self.pane_id, WorkerCommand::Focus(false));
    }

    pub(crate) fn cell_metrics(&self) -> Option<(f32, f32)> {
        self.renderer
            .metrics()
            .map(|(cell_width, cell_height, _)| (cell_width, cell_height))
    }

    pub(crate) fn acceptance_state(&self) -> (bool, Revision, GridSize) {
        (self.visible, self.model.revision(), self.model.size())
    }

    pub(crate) fn apply_updates(
        &mut self,
        updates: impl IntoIterator<Item = WorkerUpdate>,
        cx: &mut Context<Self>,
    ) {
        if !self.visible {
            return;
        }
        self.counters.ui_pump_wake();
        let mut changed = false;
        for update in updates {
            self.counters.ipc_ui_notification();
            match update {
                WorkerUpdate::BindingReady { .. } => {}
                WorkerUpdate::Snapshot { pane_id, snapshot } if pane_id == self.pane_id => {
                    match self.model.replace_snapshot(snapshot) {
                        Ok(()) => {
                            self.counters.snapshot_application();
                            self.counters.model_update();
                            changed = true;
                            self.status = None;
                        }
                        Err(error) => {
                            self.status = Some(format!("invalid recovery snapshot: {error}"));
                        }
                    }
                }
                WorkerUpdate::Deltas {
                    pane_id,
                    deltas,
                    current_revision,
                } if pane_id == self.pane_id => {
                    let had_deltas = !deltas.is_empty();
                    let mut applied = true;
                    for delta in deltas {
                        let apply_started = Instant::now();
                        match self.model.apply_delta(delta) {
                            Ok(report) => {
                                self.counters.delta_application();
                                self.counters.model_update();
                                changed = true;
                                eprintln!(
                                    "TERMSTEAD_DELTA base={} new={} rows_changed={} cells_changed={} cursor_changed={} size_changed={} model_apply_us={}",
                                    report.old_revision.0,
                                    report.new_revision.0,
                                    report.rows_changed,
                                    report.cells_changed,
                                    report.cursor_changed,
                                    report.size_changed,
                                    apply_started.elapsed().as_micros()
                                );
                            }
                            Err(error) => {
                                self.status =
                                    Some(format!("delta chain requires snapshot: {error}"));
                                self.worker
                                    .send(self.pane_id, WorkerCommand::RequestSnapshot);
                                applied = false;
                                break;
                            }
                        }
                    }
                    if applied {
                        let revision = if had_deltas {
                            self.model.revision()
                        } else {
                            current_revision
                        };
                        self.worker
                            .send(self.pane_id, WorkerCommand::Acknowledge(revision));
                    }
                }
                WorkerUpdate::Title { .. } => {}
                WorkerUpdate::Error { pane_id, error } if pane_id == self.pane_id => {
                    self.status = Some(error.clone());
                    eprintln!("termstead: {error}");
                    changed = true;
                }
                WorkerUpdate::BindingFailed { pane_id, error } if pane_id == self.pane_id => {
                    self.status = Some(error.clone());
                    eprintln!("termstead: terminal binding failed for {pane_id:?}: {error}");
                    changed = true;
                }
                WorkerUpdate::Disconnected { pane_id, error }
                    if pane_id.is_none() || pane_id == Some(self.pane_id) =>
                {
                    self.status = Some(format!("terminald disconnected: {error}"));
                    eprintln!("termstead: terminald disconnected: {error}");
                    changed = true;
                }
                _ => {}
            }
        }
        if self.cursor_blink_enabled
            && self.model.cursor().blinking
            && self.last_blink.elapsed() >= CURSOR_BLINK_INTERVAL
        {
            self.renderer.toggle_cursor_phase();
            self.last_blink = Instant::now();
            self.counters.cursor_only_invalidation();
            changed = true;
        }
        if changed {
            self.counters.window_invalidation();
            cx.notify();
        }
    }

    fn note_resize(&mut self, bounds: Bounds<gpui::Pixels>, window: &Window) {
        let Some((cell_width, cell_height, _)) = self.renderer.metrics() else {
            return;
        };
        let desired = grid_size_for_viewport(
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
            cell_width,
            cell_height,
            window.scale_factor(),
        );
        let already_pending = self
            .pending_resize
            .is_some_and(|(pending, _)| pending == desired);
        if self.last_resize == Some(desired) || already_pending {
            return;
        }
        self.pending_resize = Some((desired, Instant::now() + RESIZE_DEBOUNCE));
    }

    fn flush_resize(&mut self) -> bool {
        let Some((size, due)) = self.pending_resize else {
            return false;
        };
        if Instant::now() < due {
            return false;
        }
        if self.last_resize == Some(size) {
            self.pending_resize = None;
            return false;
        }
        if self.worker.send(self.pane_id, WorkerCommand::Resize(size)) {
            self.pending_resize = None;
            self.last_resize = Some(size);
            eprintln!(
                "TERMSTEAD_RESIZE columns={} rows={} cell_px={}x{}",
                size.columns, size.rows, size.cell_width_px, size.cell_height_px
            );
            return true;
        }
        true
    }

    fn schedule_resize_wake(&mut self) -> bool {
        if self.pending_resize.is_some() && !self.resize_wake_scheduled {
            self.resize_wake_scheduled = true;
            true
        } else {
            false
        }
    }

    fn schedule_cursor_wake(&mut self) -> bool {
        if self.cursor_blink_enabled && self.model.cursor().blinking && !self.cursor_wake_scheduled
        {
            self.cursor_wake_scheduled = true;
            true
        } else {
            false
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible {
            cx.stop_propagation();
            return;
        }
        if is_clipboard_shortcut(event) {
            if event.keystroke.key.eq_ignore_ascii_case("c") {
                self.copy_test_clipboard(cx);
            } else {
                self.paste_clipboard(_window, cx);
            }
            return;
        }
        // On Linux GPUI forwards the first unmodified/shifted key character to
        // the registered InputHandler. Let that path commit ordinary text
        // exactly once; semantic KeyInput remains authoritative for modified
        // and named keys and for release/repeat information.
        let modifiers = event.keystroke.modifiers;
        let ordinary_text = event.keystroke.key_char.is_some()
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.platform
            && !modifiers.function;
        if ordinary_text && !event.is_held {
            return;
        }
        let event_type = if event.is_held {
            terminal_core::KeyEventType::Repeat
        } else {
            terminal_core::KeyEventType::Press
        };
        let input = self.semantic_key(
            &event.keystroke.key,
            event.keystroke.key_char.as_deref(),
            event_type,
            modifiers,
        );
        self.worker.send(self.pane_id, WorkerCommand::Key(input));
        if ordinary_text {
            // GPUI's Linux platform would otherwise also commit key_char for
            // a held key after this listener returns, duplicating the semantic
            // repeat sent above.
            cx.stop_propagation();
        }
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        let input = self.semantic_key(
            &event.keystroke.key,
            event.keystroke.key_char.as_deref(),
            terminal_core::KeyEventType::Release,
            event.keystroke.modifiers,
        );
        self.worker.send(self.pane_id, WorkerCommand::Key(input));
    }

    fn on_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.locks.caps_lock = event.capslock.on;
    }

    fn semantic_key(
        &self,
        key: &str,
        key_char: Option<&str>,
        event_type: terminal_core::KeyEventType,
        modifiers: gpui::Modifiers,
    ) -> KeyInput {
        key_input_from_sample(&KeyEventSample {
            key: key.to_owned(),
            key_char: key_char.map(str::to_owned),
            modifiers: KeyModifierSample {
                shift: modifiers.shift,
                alt: modifiers.alt,
                control: modifiers.control,
                super_key: modifiers.platform,
                caps_lock: self.locks.caps_lock,
                num_lock: self.locks.num_lock,
            },
            event_type,
        })
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if !self.visible {
            return;
        }
        let Some(button) = core_mouse_button(event.button) else {
            return;
        };
        let buttons_before = self.buttons_down;
        self.set_button(event.button, true);
        if !self.send_mouse(
            event.position,
            event.modifiers,
            MouseEventKind::Press,
            Some(button),
        ) {
            self.buttons_down = buttons_before;
        }
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        let Some(button) = core_mouse_button(event.button) else {
            return;
        };
        self.set_button(event.button, false);
        self.send_mouse(
            event.position,
            event.modifiers,
            MouseEventKind::Release,
            Some(button),
        );
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if !self.visible {
            return;
        }
        self.send_mouse(event.position, event.modifiers, MouseEventKind::Move, None);
    }

    fn on_scroll(
        &mut self,
        event: &ScrollWheelEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if !self.visible {
            return;
        }
        let y = match event.delta {
            ScrollDelta::Pixels(delta) => f32::from(delta.y),
            ScrollDelta::Lines(delta) => delta.y,
        };
        if y == 0.0 {
            return;
        }
        self.send_mouse(
            event.position,
            event.modifiers,
            if y.is_sign_negative() {
                MouseEventKind::WheelUp
            } else {
                MouseEventKind::WheelDown
            },
            None,
        );
    }

    fn set_button(&mut self, button: GpuiMouseButton, pressed: bool) {
        let bit = match button {
            GpuiMouseButton::Left => Some(MouseButtons::LEFT),
            GpuiMouseButton::Middle => Some(MouseButtons::MIDDLE),
            GpuiMouseButton::Right => Some(MouseButtons::RIGHT),
            GpuiMouseButton::Navigate(_) => None,
        };
        if let Some(bit) = bit {
            if pressed {
                self.buttons_down |= bit;
            } else {
                self.buttons_down.bits &= !bit.bits;
            }
        }
    }

    fn send_mouse(
        &mut self,
        position: Point<gpui::Pixels>,
        modifiers: gpui::Modifiers,
        kind: MouseEventKind,
        button: Option<MouseButton>,
    ) -> bool {
        let Some(bounds) = self.last_bounds else {
            return false;
        };
        let Some((cell_width, cell_height, _)) = self.renderer.metrics() else {
            return false;
        };
        let geometry = GridGeometry::new(self.model.size(), cell_width, cell_height);
        let relative = termstead_terminal_render::PixelPoint {
            x: f32::from(position.x - bounds.origin.x),
            y: f32::from(position.y - bounds.origin.y),
        };
        let Some(cell) = geometry.cell_for_point(relative) else {
            return false;
        };
        let semantic_modifiers = KeyModifierSample {
            shift: modifiers.shift,
            alt: modifiers.alt,
            control: modifiers.control,
            super_key: modifiers.platform,
            caps_lock: self.locks.caps_lock,
            num_lock: self.locks.num_lock,
        };
        self.worker.send(
            self.pane_id,
            WorkerCommand::Mouse(MouseInput {
                kind,
                button,
                buttons_down: self.buttons_down,
                column: cell.column,
                row: cell.row,
                modifiers: key_modifiers(semantic_modifiers),
            }),
        )
    }

    fn clipboard_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            CLIPBOARD_TEST_TEXT.to_owned(),
        ));
        eprintln!(
            "TERMSTEAD_CLIPBOARD_TEST wrote=true async_read=true primary_selection=SUPPORTED_API_NOT_TESTED"
        );
        self.paste_clipboard(window, cx);
    }

    fn copy_test_clipboard(&self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            CLIPBOARD_TEST_TEXT.to_owned(),
        ));
        eprintln!("TERMSTEAD_CLIPBOARD copy_action=WRITE text={CLIPBOARD_TEST_TEXT:?}");
    }

    fn paste_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible {
            return;
        }
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            if let Some(active) = self.active_clipboard_read.take() {
                active.cancellation.cancel();
            }
            self.next_clipboard_request_id = self.next_clipboard_request_id.wrapping_add(1);
            let request_id = self.next_clipboard_request_id;
            let read = cx.read_from_clipboard_async(ClipboardReadOptions::terminal_paste());
            let cancellation = read.cancellation();
            self.active_clipboard_read = Some(ActiveClipboardRead {
                request_id,
                cancellation,
            });
            let entity = cx.entity();
            window
                .spawn(cx, async move |cx| {
                    let result = read.await;
                    let _ = cx.update(|_, cx| {
                        entity.update(cx, |view, _| {
                            view.complete_clipboard_read(request_id, result)
                        })
                    });
                })
                .detach();
            return;
        }

        #[allow(unreachable_code)]
        {
            let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
                self.status = Some("clipboard has no text".to_owned());
                eprintln!("TERMSTEAD_CLIPBOARD paste_action=NO_TEXT");
                return;
            };
            eprintln!(
                "TERMSTEAD_CLIPBOARD paste_action=PasteRequest bytes={}",
                text.len()
            );
            self.worker.send(self.pane_id, WorkerCommand::Paste(text));
        }
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn complete_clipboard_read(
        &mut self,
        request_id: u64,
        result: Result<gpui::ClipboardItem, ClipboardReadError>,
    ) {
        let active_request_id = self
            .active_clipboard_read
            .as_ref()
            .map(|active| active.request_id);
        if !clipboard_completion_is_current(active_request_id, request_id) {
            return;
        }
        self.active_clipboard_read = None;
        match result {
            Ok(item) => match item.text() {
                Some(text) => {
                    eprintln!(
                        "TERMSTEAD_CLIPBOARD paste_action=PasteRequest request_id={request_id} bytes={}",
                        text.len()
                    );
                    self.worker.send(self.pane_id, WorkerCommand::Paste(text));
                }
                None => {
                    self.status = Some("clipboard has no text".to_owned());
                    eprintln!("TERMSTEAD_CLIPBOARD paste_action=NO_TEXT request_id={request_id}");
                }
            },
            Err(error) => {
                self.status = Some("clipboard paste unavailable".to_owned());
                eprintln!(
                    "TERMSTEAD_CLIPBOARD paste_action=FAILED request_id={request_id} error={error:?}"
                );
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn clipboard_completion_is_current(active_request_id: Option<u64>, request_id: u64) -> bool {
    active_request_id == Some(request_id)
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl Drop for TermsteadView {
    fn drop(&mut self) {
        // Acceptance-only lifetime evidence; normal runs keep this disabled.
        if self.counters.is_enabled() {
            eprintln!("TERMSTEAD_VIEW_DROPPED pane_id={:?}", self.pane_id);
        }
        if let Some(active) = self.active_clipboard_read.take() {
            active.cancellation.cancel();
        }
    }
}

impl Render for TermsteadView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let entity = cx.entity();
        let terminal = canvas(
            |_bounds, _window, _cx| (),
            move |bounds, (), window, cx| {
                let mut schedule_resize = false;
                let mut schedule_cursor = false;
                entity.update(cx, |view, cx| {
                    view.last_bounds = Some(bounds);
                    view.counters.terminal_canvas_paint();
                    let stats = view.renderer.paint(bounds, &mut view.model, window, &mut *cx);
                    view.counters.row_cache_rebuilds(stats.rows_rebuilt);
                    if !view.startup_reported {
                        view.startup_reported = true;
                        eprintln!(
                            "TERMSTEAD_STARTUP_MS={:.3} session={} revision={}",
                            view.started.elapsed().as_secs_f64() * 1000.0,
                            view.model.session_id(),
                            view.model.revision().0
                        );
                    }
                    view.recent_paint_stats.push_back(stats);
                    while view.recent_paint_stats.len() > 16 {
                        view.recent_paint_stats.pop_front();
                    }
                    if stats.rows_rebuilt > 0 {
                        eprintln!(
                            "TERMSTEAD_PAINT rows_rebuilt={} shaped_runs={} fallback_runs={} emoji_glyphs={} painted_cells={} row_prepare_us={} paint_us={}",
                            stats.rows_rebuilt,
                            stats.shaped_runs,
                            stats.fallback_runs,
                            stats.emoji_glyphs,
                            stats.painted_cells,
                            stats.row_prepare_duration.as_micros(),
                            stats.paint_duration.as_micros()
                        );
                    } else if stats.cursor_painted {
                        eprintln!(
                            "TERMSTEAD_PAINT rows_rebuilt=0 shaped_runs=0 fallback_runs=0 emoji_glyphs=0 painted_cells={} row_prepare_us=0 paint_us={} cursor_only=true",
                            stats.painted_cells,
                            stats.paint_duration.as_micros()
                        );
                    }
                    view.note_resize(bounds, window);
                    schedule_resize = view.schedule_resize_wake();
                    schedule_cursor = view.schedule_cursor_wake();
                    window.handle_input(
                        &view.focus,
                        ElementInputHandler::new(bounds, entity.clone()),
                        &*cx,
                    );
                });
                if schedule_resize {
                    let resize_entity = entity.clone();
                    window
                        .spawn(cx, async move |cx| {
                            Timer::after(RESIZE_DEBOUNCE).await;
                            let _ = cx.update(|_, cx| {
                                resize_entity.update(cx, |view, cx| {
                                    view.resize_wake_scheduled = false;
                                    if view.flush_resize() {
                                        cx.notify();
                                    }
                                })
                            });
                        })
                        .detach();
                }
                if schedule_cursor {
                    let cursor_entity = entity.clone();
                    window
                        .spawn(cx, async move |cx| {
                            Timer::after(CURSOR_BLINK_INTERVAL).await;
                            let _ = cx.update(|_, cx| {
                                cursor_entity.update(cx, |view, cx| {
                                    view.cursor_wake_scheduled = false;
                                    view.apply_updates(Vec::new(), cx);
                                })
                            });
                        })
                        .detach();
                }
            },
        );
        div()
            .size_full()
            .bg(rgb(0x0f141a))
            .text_size(px(14.0))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .on_any_mouse_down(cx.listener(Self::on_mouse_down))
            .capture_any_mouse_up(cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll_wheel(cx.listener(Self::on_scroll))
            .child(terminal.size_full())
    }
}

impl gpui::EntityInputHandler for TermsteadView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let start = utf16_to_byte(&self.ime.text, range.start)?;
        let end = utf16_to_byte(&self.ime.text, range.end)?;
        *adjusted_range = Some(range);
        Some(self.ime.text[start..end].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.ime.selected_range.clone(),
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.ime.marked_range.clone()
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.ime.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        if !text.is_empty() {
            self.worker
                .send(self.pane_id, WorkerCommand::Text(text.to_owned()));
        }
        self.ime.text.clear();
        self.ime.marked_range = None;
        self.ime.selected_range = 0..0;
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.ime.text = new_text.to_owned();
        self.ime.marked_range = (!new_text.is_empty()).then_some(0..utf16_len(new_text));
        self.ime.selected_range = new_selected_range.unwrap_or_else(|| {
            let end = utf16_len(new_text);
            end..end
        });
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<gpui::Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<gpui::Pixels>> {
        let (cell_width, cell_height, _) = self.renderer.metrics()?;
        let geometry = GridGeometry::new(self.model.size(), cell_width, cell_height);
        cursor_rect(self.model.cursor().clone(), geometry, element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<gpui::Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

struct EmptyBenchmarkView {
    started: Instant,
    reported: bool,
    counters: BenchmarkCounters,
}

impl Render for EmptyBenchmarkView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl gpui::IntoElement {
        self.counters.window_paint();
        if !self.reported {
            self.reported = true;
            eprintln!(
                "TERMSTEAD_BENCHMARK_READY_MS={:.3}",
                self.started.elapsed().as_secs_f64() * 1000.0
            );
        }
        div().size_full().bg(rgb(0x0f141a))
    }
}

fn static_benchmark_snapshot() -> FullSnapshot {
    let size = GridSize {
        columns: GridSize::DEFAULT_COLUMNS,
        rows: GridSize::DEFAULT_ROWS,
        cell_width_px: 8,
        cell_height_px: 16,
    };
    let mut rows =
        vec![vec![benchmark_blank_cell(); usize::from(size.columns)]; usize::from(size.rows)];
    let mut column = 0;
    benchmark_write_ascii(
        &mut rows,
        0,
        &mut column,
        "Termstead GPUI static terminal benchmark",
    );
    column = 0;
    benchmark_write_ascii(&mut rows, 1, &mut column, "80x24 fallback: ");
    for character in ['界', '日', '本'] {
        benchmark_write_wide(&mut rows, 1, &mut column, character);
    }
    benchmark_write_ascii(&mut rows, 1, &mut column, " emoji: ");
    for character in ['😀', '🚀'] {
        benchmark_write_wide(&mut rows, 1, &mut column, character);
    }
    column = 0;
    benchmark_write_ascii(&mut rows, 2, &mut column, "combining: ");
    benchmark_write_cell(&mut rows, 2, &mut column, 'e', vec!['\u{301}'], 1);
    benchmark_write_ascii(&mut rows, 2, &mut column, " box: ┌─┬┐│┼└─┴┘");
    column = 0;
    benchmark_write_ascii(&mut rows, 3, &mut column, "symbols: ★ → λ ⚙  Powerline: ");
    benchmark_write_ascii(&mut rows, 3, &mut column, "");
    FullSnapshot {
        session_id: SessionId::new(),
        revision: Revision(1),
        size,
        title: "Termstead benchmark".to_owned(),
        display_offset: 0,
        cursor: CursorWire {
            row: 0,
            column: 0,
            shape: 0,
            visible: true,
            blinking: false,
        },
        rows,
    }
}

fn benchmark_blank_cell() -> CellWire {
    CellWire {
        base: ' ',
        zero_width: Vec::new(),
        fg: ColorWire::Default,
        bg: ColorWire::Default,
        underline_color: None,
        attrs: 0,
        width: 1,
        hyperlink: None,
    }
}

fn benchmark_write_ascii(rows: &mut [Vec<CellWire>], row: usize, column: &mut usize, text: &str) {
    for character in text.chars() {
        benchmark_write_cell(rows, row, column, character, Vec::new(), 1);
    }
}

fn benchmark_write_wide(
    rows: &mut [Vec<CellWire>],
    row: usize,
    column: &mut usize,
    character: char,
) {
    benchmark_write_cell(rows, row, column, character, Vec::new(), 2);
}

fn benchmark_write_cell(
    rows: &mut [Vec<CellWire>],
    row: usize,
    column: &mut usize,
    base: char,
    zero_width: Vec<char>,
    width: u8,
) {
    assert!(*column < rows[row].len());
    rows[row][*column] = CellWire {
        base,
        zero_width,
        fg: ColorWire::Default,
        bg: ColorWire::Default,
        underline_color: None,
        attrs: 0,
        width,
        hyperlink: None,
    };
    *column += 1;
    if width == 2 {
        assert!(*column < rows[row].len());
        let mut continuation = benchmark_blank_cell();
        continuation.width = 0;
        rows[row][*column] = continuation;
        *column += 1;
    }
}

/// Run the app after the synchronous worker handshake. Socket reads never run
/// on the GPUI event thread after the window is created.
fn run_with_args(args: AppArgs) -> Result<(), String> {
    let benchmark = BenchmarkConfig::from_args(&args)?;
    let tab_script = args
        .benchmark_tab_script
        .as_deref()
        .map(parse_tab_acceptance_script)
        .transpose()?;
    if benchmark.mode == BenchmarkMode::EmptyWindow {
        return run_empty_benchmark(&args, benchmark.counters);
    }

    let started = Instant::now();
    let pane_id = PaneId::new();
    let (worker, mut snapshot) = if benchmark.mode == BenchmarkMode::StaticTerminal {
        (WorkerHandle::disabled(), static_benchmark_snapshot())
    } else {
        WorkerHandle::start(
            &args,
            benchmark.sync_enabled,
            benchmark.counters.clone(),
            pane_id,
        )?
    };
    if args.benchmark_force_cursor_blink {
        snapshot.cursor.blinking = true;
        eprintln!("TERMSTEAD_BENCHMARK_CURSOR_OVERRIDE blinking=true");
    }
    let report_counters = benchmark.counters.clone();
    let scenario_name = benchmark.scenario_name(args.benchmark_rapid_resize);
    let shutdown_worker = worker.clone();
    if let Err(error) = TerminalModel::from_snapshot(snapshot.clone()) {
        shutdown_worker.shutdown();
        return Err(error.to_string());
    }
    let exit_after = args.exit_after_ms.map(Duration::from_millis);
    let measurement_after = args.benchmark_measure_after_ms.map(Duration::from_millis);
    let measurement_counters = benchmark.counters.clone();
    let tab_script_for_window = tab_script.clone();
    let mut ui_wake_receiver = worker.take_ui_wake_receiver();
    Application::new().run(move |cx: &mut App| {
        let window_args = args.clone();
        let window_worker = worker.clone();
        let window_snapshot = snapshot.clone();
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(960.0), px(480.0)),
                    cx,
                ))),
                ..Default::default()
            },
            move |window, cx| {
                window.set_app_id("com.termstead.Termstead");
                let shell_entity = cx.new(|cx| {
                    WindowShell::new(
                        window_snapshot,
                        window_worker,
                        pane_id,
                        &window_args,
                        benchmark,
                        started,
                        window,
                        cx,
                    )
                });
                let terminal_entity = shell_entity
                    .read(cx)
                    .active_terminal_entity()
                    .expect("initial shell tab is present");
                if let Some(actions) = tab_script_for_window {
                    eprintln!("TERMSTEAD_TAB_SCRIPT scheduled actions={}", actions.len());
                    let script_shell = shell_entity.clone();
                    window
                        .spawn(cx, async move |cx| {
                            for action in actions {
                                match &action {
                                    TabAcceptanceAction::Wait(duration) => {
                                        Timer::after(*duration).await;
                                    }
                                    TabAcceptanceAction::Dump(label) => {
                                        let label = label.clone();
                                        let _ = cx.update(|window, cx| {
                                            script_shell.update(cx, |shell, cx| {
                                                shell.acceptance_dump(&label, cx);
                                            });
                                            let _ = window;
                                        });
                                    }
                                    TabAcceptanceAction::Exit => {
                                        let _ = cx.update(|_, cx| cx.quit());
                                        break;
                                    }
                                    _ => {
                                        let _ = cx.update(|window, cx| {
                                            script_shell.update(cx, |shell, cx| {
                                                shell.run_acceptance_action(
                                                    &action, window, cx,
                                                );
                                            });
                                        });
                                    }
                                }
                            }
                        })
                        .detach();
                }
                if let Some(measure_after) = measurement_after {
                    let measurement_counters = measurement_counters.clone();
                    window
                        .spawn(cx, async move |cx| {
                            Timer::after(measure_after).await;
                            let _ = cx.update(|_, _| {});
                            measurement_counters.begin_measurement();
                        })
                        .detach();
                }
                if window_args.benchmark_rapid_resize {
                    window
                        .spawn(cx, async move |cx| {
                            let mut final_size = size(px(960.0), px(480.0));
                            for index in 0..100 {
                                final_size = size(
                                    px(720.0 + (index % 11) as f32 * 17.0),
                                    px(360.0 + (index % 7) as f32 * 13.0),
                                );
                                let _ = cx.update(|window, _| window.resize(final_size));
                                Timer::after(Duration::from_millis(5)).await;
                            }
                            Timer::after(Duration::from_millis(100)).await;
                            let _ = cx.update(|window, _| {
                                eprintln!(
                                    "TERMSTEAD_RAPID_RESIZE count=100 requested_final={:?} actual_bounds={:?}",
                                    final_size,
                                    window.inner_window_bounds(),
                                );
                            });
                        })
                        .detach();
                }
                if window_args.clipboard_test {
                    eprintln!("TERMSTEAD_CLIPBOARD_TEST scheduled");
                    let clipboard_entity = terminal_entity.clone();
                    window
                        .spawn(cx, async move |cx| {
                            // Let the window acquire focus and publish its clipboard
                            // source before running the bounded probe.
                            Timer::after(Duration::from_millis(150)).await;
                            let _ = cx.update(|window, cx| {
                                clipboard_entity
                                    .update(cx, |view, cx| view.clipboard_test(window, cx))
                            });
                        })
                        .detach();
                }
                if let Some(count) = window_args.benchmark_clipboard_paste_count {
                    let delay_ms = window_args.benchmark_clipboard_paste_after_ms.unwrap_or(0);
                    let interval = Duration::from_millis(
                        window_args.benchmark_clipboard_paste_interval_ms,
                    );
                    eprintln!(
                        "TERMSTEAD_CLIPBOARD_TEST external_paste_repeat_scheduled count={count} delay_ms={delay_ms} interval_ms={}",
                        interval.as_millis()
                    );
                    let clipboard_shell = shell_entity.clone();
                    window
                        .spawn(cx, async move |cx| {
                            Timer::after(Duration::from_millis(delay_ms)).await;
                            for index in 0..count {
                                let _ = cx.update(|window, cx| {
                                    clipboard_shell
                                        .update(cx, |shell, cx| shell.paste_active(window, cx))
                                });
                                if index + 1 < count {
                                    Timer::after(interval).await;
                                }
                            }
                        })
                        .detach();
                } else if let Some(delay_ms) = window_args.benchmark_clipboard_paste_after_ms {
                    eprintln!(
                        "TERMSTEAD_CLIPBOARD_TEST external_paste_scheduled delay_ms={delay_ms}"
                    );
                    let clipboard_shell = shell_entity.clone();
                    window
                        .spawn(cx, async move |cx| {
                            Timer::after(Duration::from_millis(delay_ms)).await;
                            let _ = cx.update(|window, cx| {
                                clipboard_shell
                                    .update(cx, |shell, cx| shell.paste_active(window, cx))
                            });
                        })
                        .detach();
                }
                if let Some(mut wake_receiver) = ui_wake_receiver.take() {
                    let pump_shell = shell_entity.clone();
                    window
                        .spawn(cx, async move |cx| {
                            while wake_receiver.next().await.is_some() {
                                if cx
                                    .update_window_entity(&pump_shell, |shell, window, cx| {
                                        shell.pump_all(window, cx);
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        })
                        .detach();
                }
                if let Some(exit_after) = exit_after {
                    window
                        .spawn(cx, async move |cx| {
                            Timer::after(exit_after).await;
                            let _ = cx.update(|_, cx| cx.quit());
                        })
                        .detach();
                }
                shell_entity
            },
        )
        .expect("open Termstead window");
        cx.activate(true);
    });
    shutdown_worker.shutdown();
    report_counters.print_report(scenario_name, started.elapsed());
    Ok(())
}

fn run_empty_benchmark(args: &AppArgs, counters: BenchmarkCounters) -> Result<(), String> {
    let started = Instant::now();
    let exit_after = args.exit_after_ms.map(Duration::from_millis);
    let measurement_after = args.benchmark_measure_after_ms.map(Duration::from_millis);
    let measurement_counters = counters.clone();
    let report_counters = counters.clone();
    Application::new().run(move |cx: &mut App| {
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(960.0), px(480.0)),
                    cx,
                ))),
                ..Default::default()
            },
            move |window, cx| {
                window.set_app_id("com.termstead.Termstead");
                let view = cx.new(|_| EmptyBenchmarkView {
                    started,
                    reported: false,
                    counters: counters.clone(),
                });
                if let Some(measure_after) = measurement_after {
                    let measurement_counters = measurement_counters.clone();
                    window
                        .spawn(cx, async move |cx| {
                            Timer::after(measure_after).await;
                            let _ = cx.update(|_, _| {});
                            measurement_counters.begin_measurement();
                        })
                        .detach();
                }
                if let Some(exit_after) = exit_after {
                    window
                        .spawn(cx, async move |cx| {
                            Timer::after(exit_after).await;
                            let _ = cx.update(|_, cx| cx.quit());
                        })
                        .detach();
                }
                view
            },
        )
        .expect("open benchmark window");
        cx.activate(true);
    });
    report_counters.print_report("empty-window", started.elapsed());
    Ok(())
}

fn is_clipboard_shortcut(event: &KeyDownEvent) -> bool {
    event.keystroke.modifiers.control
        && event.keystroke.modifiers.shift
        && (event.keystroke.key.eq_ignore_ascii_case("c")
            || event.keystroke.key.eq_ignore_ascii_case("v"))
}

fn core_mouse_button(button: GpuiMouseButton) -> Option<MouseButton> {
    match button {
        GpuiMouseButton::Left => Some(MouseButton::Left),
        GpuiMouseButton::Middle => Some(MouseButton::Middle),
        GpuiMouseButton::Right => Some(MouseButton::Right),
        GpuiMouseButton::Navigate(_) => None,
    }
}

fn key_modifiers(sample: KeyModifierSample) -> terminal_core::KeyModifiers {
    let mut modifiers = terminal_core::KeyModifiers::empty();
    if sample.shift {
        modifiers |= terminal_core::KeyModifiers::SHIFT;
    }
    if sample.alt {
        modifiers |= terminal_core::KeyModifiers::ALT;
    }
    if sample.control {
        modifiers |= terminal_core::KeyModifiers::CONTROL;
    }
    if sample.super_key {
        modifiers |= terminal_core::KeyModifiers::SUPER;
    }
    if sample.caps_lock {
        modifiers |= terminal_core::KeyModifiers::CAPS_LOCK;
    }
    if sample.num_lock {
        modifiers |= terminal_core::KeyModifiers::NUM_LOCK;
    }
    modifiers
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn utf16_to_byte(text: &str, index: usize) -> Option<usize> {
    if index == 0 {
        return Some(0);
    }
    let mut utf16_index = 0;
    for (byte_index, character) in text.char_indices() {
        if utf16_index == index {
            return Some(byte_index);
        }
        utf16_index += character.len_utf16();
    }
    (utf16_index == index).then_some(text.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_ipc::ClientError;

    #[test]
    fn utf16_ranges_handle_non_bmp_composition() {
        let text = "a😀b";
        assert_eq!(utf16_len(text), 4);
        assert_eq!(utf16_to_byte(text, 1), Some(1));
        assert_eq!(utf16_to_byte(text, 3), Some(5));
        assert_eq!(utf16_to_byte(text, 4), Some(6));
        assert_eq!(utf16_to_byte(text, 5), None);
    }

    #[test]
    fn connection_path_is_unambiguous() {
        let path = PathBuf::from("/run/user/1000/termstead/daemon.sock");
        let error = connection_error(
            &path,
            ClientError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, "missing")),
        );
        assert!(error.contains("Start terminald first"));
        assert!(error.contains(path.to_str().unwrap()));
    }

    #[test]
    fn mouse_and_modifier_adapters_preserve_semantic_bits() {
        assert_eq!(
            core_mouse_button(GpuiMouseButton::Left),
            Some(MouseButton::Left)
        );
        assert_eq!(
            core_mouse_button(GpuiMouseButton::Middle),
            Some(MouseButton::Middle)
        );
        assert_eq!(
            core_mouse_button(GpuiMouseButton::Right),
            Some(MouseButton::Right)
        );

        let modifiers = key_modifiers(KeyModifierSample {
            shift: true,
            alt: true,
            control: true,
            super_key: true,
            caps_lock: true,
            num_lock: true,
        });
        assert!(modifiers.contains(terminal_core::KeyModifiers::SHIFT));
        assert!(modifiers.contains(terminal_core::KeyModifiers::ALT));
        assert!(modifiers.contains(terminal_core::KeyModifiers::CONTROL));
        assert!(modifiers.contains(terminal_core::KeyModifiers::SUPER));
        assert!(modifiers.contains(terminal_core::KeyModifiers::CAPS_LOCK));
        assert!(modifiers.contains(terminal_core::KeyModifiers::NUM_LOCK));
    }

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    #[test]
    fn stale_clipboard_completion_cannot_match_a_superseding_request() {
        let mut active_request_id = Some(1);
        assert!(clipboard_completion_is_current(active_request_id, 1));

        active_request_id = Some(2);
        assert!(clipboard_completion_is_current(active_request_id, 2));
        assert!(!clipboard_completion_is_current(Some(2), 1));
        active_request_id = None;
        assert!(!clipboard_completion_is_current(active_request_id, 2));
    }

    #[test]
    fn tab_acceptance_script_is_finite_and_uses_stable_action_types() {
        let actions = parse_tab_acceptance_script(
            "new,wait:25,next,paste,send:1:echo marker\\n,close:0,dump:state,exit",
        )
        .expect("acceptance script parses");

        assert!(matches!(actions[0], TabAcceptanceAction::NewTab));
        assert!(matches!(actions[1], TabAcceptanceAction::Wait(_)));
        assert!(matches!(actions[2], TabAcceptanceAction::NextTab));
        assert!(matches!(actions[3], TabAcceptanceAction::Paste));
        assert!(matches!(
            &actions[4],
            TabAcceptanceAction::Send { index: 1, text } if text == "echo marker\n"
        ));
        assert!(matches!(actions[5], TabAcceptanceAction::CloseIndex(0)));
        assert!(matches!(
            &actions[6],
            TabAcceptanceAction::Dump(label) if label == "state"
        ));
        assert!(matches!(actions[7], TabAcceptanceAction::Exit));
    }

    #[test]
    fn split_acceptance_script_uses_typed_pane_actions() {
        let actions = parse_tab_acceptance_script(
            "split-right,split-down,pane-next,pane-left,resize-right,send-pane:1:echo pane\\n,close-pane",
        )
        .expect("split acceptance script parses");

        assert!(matches!(actions[0], TabAcceptanceAction::SplitRight));
        assert!(matches!(actions[1], TabAcceptanceAction::SplitDown));
        assert!(matches!(actions[2], TabAcceptanceAction::PaneNext));
        assert!(matches!(
            actions[3],
            TabAcceptanceAction::PaneDirection(Direction::Left)
        ));
        assert!(matches!(
            actions[4],
            TabAcceptanceAction::Resize(Direction::Right)
        ));
        assert!(matches!(
            &actions[5],
            TabAcceptanceAction::SendPane { index: 1, text } if text == "echo pane\n"
        ));
        assert!(matches!(actions[6], TabAcceptanceAction::ClosePane));
    }
}
