// Slint's generated item-tree vtables contain an internal `allow(unsafe_code)`
// which conflicts with a crate-level `forbid`. The proof itself contains no
// handwritten unsafe code; keep the stricter deny lint for the hand-written
// surface while allowing the framework's generated implementation.
#![deny(unsafe_code)]

use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::{Duration, Instant};

use clap::Parser;
use slint::{Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use termstead_ui_common::{
    CELL_HEIGHT_PX, CELL_WIDTH_PX, CellRect, LIST_ROWS, TERMINAL_COLUMNS, TERMINAL_ROWS, UiModel,
    Workload, build_render_plan, daemon_smoke, raster_dimensions, rasterize_terminal,
    validate_geometry, virtual_rows,
};

slint::slint! {
    import { Button, ComboBox, HorizontalBox, LineEdit, ListView, VerticalBox } from "std-widgets.slint";

    export component ProofWindow inherits Window {
        in property <image> terminal-image;
        in property <[string]> result-rows;
        in property <string> status;
        callback tab-clicked(int);
        callback menu-clicked();

        preferred-width: 1440px;
        preferred-height: 960px;
        title: "Termstead Slint renderer proof";

        VerticalBox {
            spacing: 6px;
            padding: 8px;

            HorizontalBox {
                spacing: 4px;
                Button { text: "tab-0"; clicked => { root.tab-clicked(0); } }
                Button { text: "tab-1"; clicked => { root.tab-clicked(1); } }
                Button { text: "tab-2"; clicked => { root.tab-clicked(2); } }
                Button { text: "tab-3"; clicked => { root.tab-clicked(3); } }
                Button { text: "tab-4"; clicked => { root.tab-clicked(4); } }
                Button { text: "tab-5"; clicked => { root.tab-clicked(5); } }
                Button { text: "tab-6"; clicked => { root.tab-clicked(6); } }
                Button { text: "tab-7"; clicked => { root.tab-clicked(7); } }
                Button { text: "tab-8"; clicked => { root.tab-clicked(8); } }
                Button { text: "tab-9"; clicked => { root.tab-clicked(9); } }
            }

            HorizontalBox {
                spacing: 8px;

                Rectangle {
                    width: 260px;
                    background: #111722;
                    VerticalBox {
                        padding: 8px;
                        spacing: 4px;
                        Text { text: "10,000-row virtual list"; color: #7fc2ff; }
                        ListView {
                            for row in result-rows: Rectangle {
                                height: 21px;
                                Text { text: row; color: #aab4c3; }
                            }
                        }
                    }
                }

                VerticalBox {
                    spacing: 6px;
                    HorizontalBox {
                        spacing: 6px;
                        LineEdit { text: "Open command palette…"; placeholder-text: "Command palette"; }
                        ComboBox { model: ["Idle", "Single cell", "Full screen", "Flood"]; }
                        Button { text: "menu"; clicked => { root.menu-clicked(); } }
                    }
                    Rectangle {
                        background: #0f121a;
                        Image {
                            source: root.terminal-image;
                            image-fit: contain;
                            width: parent.width;
                            height: parent.height;
                        }
                    }
                    Text { text: root.status; color: #8292a2; }
                }
            }
        }
    }
}

#[derive(Clone, Debug, Parser)]
#[command(
    name = "termstead-slint-proof",
    about = "Termstead Slint UI and terminal-render proof"
)]
struct Args {
    #[arg(long, default_value = "full-screen")]
    workload: String,
    #[arg(long, default_value_t = 1)]
    panes: usize,
    #[arg(long, default_value_t = 0)]
    hidden_terminals: usize,
    #[arg(long, default_value_t = 1.0)]
    scale: f32,
    #[arg(long, default_value_t = 1000)]
    exit_after_ms: u64,
    #[arg(long)]
    animate: bool,
    #[arg(long)]
    daemon_socket: Option<PathBuf>,
    #[arg(long)]
    session: Option<String>,
}

fn make_terminal_image(scale: f32, selection: Option<CellRect>) -> Image {
    let (width, height, bytes) = rasterize_terminal(&UiModel::default().terminal, scale, selection);
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    let (pixels, remainder) = bytes.as_chunks::<4>();
    debug_assert!(remainder.is_empty());
    for (pixel, rgba) in buffer.make_mut_slice().iter_mut().zip(pixels) {
        *pixel = Rgba8Pixel {
            r: rgba[0],
            g: rgba[1],
            b: rgba[2],
            a: rgba[3],
        };
    }
    Image::from_rgba8(buffer)
}

fn make_hidden_terminal_image() -> Image {
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(1, 1);
    buffer.make_mut_slice()[0] = Rgba8Pixel {
        r: 15,
        g: 18,
        b: 26,
        a: 255,
    };
    Image::from_rgba8(buffer)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    validate_geometry(args.scale)?;
    let workload = Workload::parse(&args.workload).unwrap_or(Workload::FullScreen);
    let plan = build_render_plan(
        &UiModel::default().terminal,
        workload,
        true,
        args.panes,
        args.hidden_terminals,
    );
    if let Some(socket) = &args.daemon_socket {
        let smoke = daemon_smoke(socket, args.session.as_deref())?;
        println!(
            "DAEMON_SMOKE session={} snapshot_revision={} current_revision={} deltas={} cells={}",
            smoke.session_id,
            smoke.snapshot_revision,
            smoke.current_revision,
            smoke.delta_count,
            smoke.snapshot_cells
        );
    }

    let backend = std::env::var("SLINT_BACKEND").unwrap_or_else(|_| "winit-femtovg".to_owned());
    if backend != "winit-femtovg" {
        return Err(
            format!("Slint proof requires SLINT_BACKEND=winit-femtovg; got {backend}").into(),
        );
    }
    slint::BackendSelector::new()
        .backend_name("winit-femtovg".into())
        .select()?;

    let app = ProofWindow::new()?;
    let rows = VecModel::from(
        virtual_rows(0, LIST_ROWS)
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    );
    app.set_result_rows(ModelRc::new(rows));
    // A hidden terminal is intentionally represented by a constant 1x1 image:
    // do not traverse or rasterize its 160x50 model for this proof workload.
    let terminal_image = if args.hidden_terminals > 0 {
        make_hidden_terminal_image()
    } else {
        make_terminal_image(
            args.scale,
            matches!(workload, Workload::Scroll).then_some(CellRect {
                column: 2,
                row: 6,
                columns: 12,
                rows: 1,
            }),
        )
    };
    app.set_terminal_image(terminal_image);
    app.set_status(SharedString::from(format!(
        "Slint Winit/Femtovg image surface | workload={workload} | painted-cells={} | background-runs={} | glyph-runs={} | {} panes | scale={}",
        plan.painted_cells, plan.background_runs, plan.glyph_runs, args.panes, args.scale
    )));
    println!(
        "SLINT_METRIC frames=1 painted_cells={} background_runs={} glyph_runs={} workload={} panes={} scale={} hidden_terminals={}",
        plan.painted_cells,
        plan.background_runs,
        plan.glyph_runs,
        workload,
        args.panes,
        args.scale,
        args.hidden_terminals
    );
    app.on_tab_clicked(|tab| println!("SLINT_EVENT tab={tab}"));
    app.on_menu_clicked(|| println!("SLINT_EVENT menu"));
    app.show()?;

    let alive = Arc::new(AtomicBool::new(true));
    let exit_alive = Arc::clone(&alive);
    let exit_after = Duration::from_millis(args.exit_after_ms);
    thread::spawn(move || {
        thread::sleep(exit_after);
        exit_alive.store(false, Ordering::Release);
        let _ = slint::invoke_from_event_loop(|| {
            let _ = slint::quit_event_loop();
        });
    });

    if args.animate {
        let animation_alive = Arc::clone(&alive);
        let weak = app.as_weak();
        thread::spawn(move || {
            let started = Instant::now();
            while animation_alive.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(16));
                let phase = started.elapsed().as_millis() / 16;
                let weak = weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = weak.upgrade() {
                        app.set_status(SharedString::from(format!(
                            "Slint controlled animation phase={phase} (terminal image is not repainted by idle animation)"
                        )));
                    }
                });
            }
        });
    }

    slint::run_event_loop()?;
    Ok(())
}

#[allow(dead_code)]
fn _proof_dimensions(scale: f32) -> (u32, u32) {
    raster_dimensions(scale)
}

#[allow(dead_code)]
const _PROOF_GRID: (usize, usize, u32, u32) = (
    TERMINAL_COLUMNS,
    TERMINAL_ROWS,
    CELL_WIDTH_PX,
    CELL_HEIGHT_PX,
);
