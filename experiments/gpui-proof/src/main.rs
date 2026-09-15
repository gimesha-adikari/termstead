#![forbid(unsafe_code)]

use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::Parser;
use gpui::{
    App, Application, Bounds, ContentMask, Context, FocusHandle, KeyDownEvent, Render,
    SharedString, StrikethroughStyle, TextRun, UnderlineStyle, Window, WindowBounds, WindowOptions,
    canvas, div, fill, font, point, prelude::*, px, rgb, size, uniform_list,
};
use termstead_ui_common::{
    CELL_HEIGHT_PX, CELL_WIDTH_PX, Cell, LIST_ROWS, PaintPlan, Rgba, TERMINAL_COLUMNS,
    TERMINAL_ROWS, TerminalGrid, UiModel, Workload, build_render_plan, cell_pixel_rect,
    daemon_smoke, raster_dimensions, validate_geometry,
};

#[derive(Clone, Debug, Parser)]
#[command(
    name = "termstead-gpui-proof",
    about = "Termstead GPUI UI and terminal-render proof"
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

struct ProofView {
    args: Args,
    workload: Workload,
    model: UiModel,
    focus_handle: FocusHandle,
    first_frame: bool,
    frame_count: u64,
    painted_cells: usize,
    last_frame: Option<Instant>,
    frame_intervals: Vec<Duration>,
}

impl ProofView {
    fn new(args: Args, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let workload = Workload::parse(&args.workload).unwrap_or(Workload::FullScreen);
        Self {
            args,
            workload,
            model: UiModel::default(),
            focus_handle: cx.focus_handle(),
            first_frame: true,
            frame_count: 0,
            painted_cells: 0,
            last_frame: None,
            frame_intervals: Vec::new(),
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key.eq_ignore_ascii_case("tab") {
            self.model
                .choose_tab(self.model.active_tab.saturating_add(1));
            cx.notify();
        } else if let Some(text) = &event.keystroke.key_char {
            self.model.command_text.push_str(text);
            cx.notify();
        }
    }

    fn select_tab(&mut self, tab: usize, _window: &mut Window, cx: &mut Context<Self>) {
        self.model.choose_tab(tab);
        self.model.focused_control = format!("tab-{tab}");
        cx.notify();
    }

    fn paint_terminal(
        bounds: Bounds<gpui::Pixels>,
        plan: &PaintPlan,
        grid: &TerminalGrid,
        scale: f32,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (width, height) = raster_dimensions(scale);
        let terminal_bounds = Bounds {
            origin: bounds.origin,
            size: size(px(width as f32), px(height as f32)),
        };
        if plan.painted_cells == 0 && plan.selection_count == 0 && plan.cursor_count == 0 {
            // A hidden terminal has no visible layers. Avoid even submitting the
            // background quad; its parent surface already supplies the shell color.
            return;
        }
        window.with_content_mask(
            Some(ContentMask {
                bounds: terminal_bounds,
            }),
            |window| {
                window.paint_quad(fill(terminal_bounds, rgb(0x0f121a)));
                if plan.selection_count > 0 {
                    let selection = cell_pixel_rect(2, 6, scale);
                    let selection_bounds = Bounds {
                        origin: point(
                            bounds.origin.x + px(selection.x as f32),
                            bounds.origin.y + px(selection.y as f32),
                        ),
                        size: size(
                            px(selection.width as f32 * 12.0),
                            px(selection.height as f32),
                        ),
                    };
                    // Selection is a background layer and must be below glyphs.
                    window.paint_quad(fill(selection_bounds, rgb(0x264f78)));
                }
                for dirty in &plan.dirty_rects {
                    let row_end = (dirty.row + dirty.rows).min(grid.rows);
                    let column_end = (dirty.column + dirty.columns).min(grid.columns);
                    for row in dirty.row..row_end {
                        let mut background_start = dirty.column;
                        let mut background = terminal_colors(grid.cell(row, dirty.column)).1;
                        for column in dirty.column..=column_end {
                            let changed = column == column_end
                                || terminal_colors(grid.cell(row, column)).1 != background;
                            if changed {
                                let start = cell_pixel_rect(background_start, row, scale);
                                let end = cell_pixel_rect(column, row, scale);
                                let run_bounds = Bounds {
                                    origin: point(
                                        bounds.origin.x + px(start.x as f32),
                                        bounds.origin.y + px(start.y as f32),
                                    ),
                                    size: size(
                                        px(end.x.saturating_sub(start.x) as f32),
                                        px(start.height as f32),
                                    ),
                                };
                                window.paint_quad(fill(run_bounds, gpui_color(background)));
                                if column < column_end {
                                    background_start = column;
                                    background = terminal_colors(grid.cell(row, column)).1;
                                }
                            }
                        }

                        let mut text = String::new();
                        let mut text_runs = Vec::new();
                        for column in dirty.column..column_end {
                            let cell = grid.cell(row, column);
                            if cell.width != 0 {
                                let display_text = cell.display_text();
                                text.push_str(&display_text);
                                let (foreground, _) = terminal_colors(cell);
                                let mut cell_font = font("DejaVu Sans Mono");
                                if cell.attrs.bold {
                                    cell_font = cell_font.bold();
                                }
                                if cell.attrs.italic {
                                    cell_font = cell_font.italic();
                                }
                                text_runs.push(TextRun {
                                    len: display_text.len(),
                                    font: cell_font,
                                    color: gpui_color(foreground).into(),
                                    background_color: None,
                                    underline: cell.attrs.underline.then_some(UnderlineStyle {
                                        thickness: px(1.0),
                                        color: None,
                                        wavy: false,
                                    }),
                                    strikethrough: cell.attrs.strikethrough.then_some(
                                        StrikethroughStyle {
                                            thickness: px(1.0),
                                            color: None,
                                        },
                                    ),
                                });
                            }
                        }
                        if !text.is_empty() {
                            let line = window.text_system().shape_line(
                                SharedString::from(text),
                                px(13.0 * scale),
                                &text_runs,
                                None,
                            );
                            let origin = point(
                                bounds.origin.x
                                    + px((dirty.column as u32 * CELL_WIDTH_PX) as f32 * scale),
                                bounds.origin.y
                                    + px((row as u32 * CELL_HEIGHT_PX + 13) as f32 * scale),
                            );
                            let _ =
                                line.paint(origin, px(CELL_HEIGHT_PX as f32 * scale), window, cx);
                        }
                    }
                }

                if plan.cursor_count > 0 && grid.cursor.visible {
                    let cursor = cell_pixel_rect(grid.cursor.column, grid.cursor.row, scale);
                    let cursor_bounds = Bounds {
                        origin: point(
                            bounds.origin.x + px(cursor.x as f32),
                            bounds.origin.y + px(cursor.y as f32),
                        ),
                        size: size(px(2.0 * scale), px(cursor.height as f32)),
                    };
                    window.paint_quad(fill(cursor_bounds, rgb(0x7fc2ff)));
                }
            },
        );
    }
}

impl Render for ProofView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        if let Some(previous) = self.last_frame.replace(now) {
            self.frame_intervals
                .push(now.saturating_duration_since(previous));
        }
        if self.args.animate {
            self.model.advance_animation();
            window.request_animation_frame();
        }
        let plan = build_render_plan(
            &self.model.terminal,
            self.workload,
            self.first_frame,
            self.args.panes,
            self.args.hidden_terminals,
        );
        self.first_frame = false;
        self.frame_count = self.frame_count.saturating_add(1);
        self.painted_cells = self.painted_cells.saturating_add(plan.painted_cells);
        let terminal_grid = self.model.terminal.clone();
        let terminal_scale = self.args.scale;
        let terminal_plan = plan.clone();

        let mut tabs = div().flex().gap_1().h(px(32.0));
        for tab in 0..10 {
            let selected = tab == self.model.active_tab;
            tabs = tabs.child(
                div()
                    .id(("tab", tab))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if selected {
                        rgb(0x27496d)
                    } else {
                        rgb(0x1a202c)
                    })
                    .text_color(rgb(0xd6dbe6))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_tab(tab, window, cx);
                    }))
                    .child(format!("tab-{tab}")),
            );
        }

        let list = uniform_list(
            "virtual-results",
            LIST_ROWS,
            cx.processor(|_this, range: Range<usize>, _window, _cx| {
                range
                    .map(|row| {
                        div()
                            .id(row)
                            .h(px(21.0))
                            .px_2()
                            .text_color(rgb(0xaab4c3))
                            .child(format!("row {row:05}  — virtualized command result"))
                    })
                    .collect()
            }),
        )
        .h_full();

        let terminal = canvas(
            |_bounds, _window, _cx| (),
            move |bounds, (), window, cx| {
                Self::paint_terminal(
                    bounds,
                    &terminal_plan,
                    &terminal_grid,
                    terminal_scale,
                    window,
                    cx,
                )
            },
        )
        .w(px(
            (TERMINAL_COLUMNS as u32 * CELL_WIDTH_PX) as f32 * terminal_scale
        ))
        .h(px(
            (TERMINAL_ROWS as u32 * CELL_HEIGHT_PX) as f32 * terminal_scale
        ));

        div()
            .size_full()
            .bg(rgb(0x080a0f))
            .text_size(px(13.0))
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .p_2()
                    .gap_2()
                    .child(tabs)
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .gap_2()
                            .child(
                                div()
                                    .w(px(260.0))
                                    .h_full()
                                    .bg(rgb(0x111722))
                                    .p_2()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(div().text_color(rgb(0x7fc2ff)).child("10,000-row virtual list"))
                                    .child(list),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .id("command-palette")
                                                    .track_focus(&self.focus_handle)
                                                    .border_1()
                                                    .border_color(rgb(0x27496d))
                                                    .px_2()
                                                    .py_1()
                                                    .text_color(rgb(0xd6dbe6))
                                                    .child(self.model.command_text.clone()),
                                            )
                                            .child(
                                                div()
                                                    .id("dropdown")
                                                    .cursor_pointer()
                                                    .bg(rgb(0x1a202c))
                                                    .px_2()
                                                    .py_1()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.model.dropdown_open = !this.model.dropdown_open;
                                                        cx.notify();
                                                    }))
                                                    .child(if self.model.dropdown_open {
                                                        "menu open"
                                                    } else {
                                                        "menu"
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .overflow_hidden()
                                            .bg(rgb(0x0f121a))
                                            .child(terminal),
                                    )
                                    .child(
                                        div()
                                            .h(px(28.0))
                                            .text_color(rgb(0x8292a2))
                                            .child(format!(
                                                "GPUI canvas | workload={} | frame={} | painted-cells={} | {} panes",
                                                self.workload,
                                                self.frame_count,
                                                self.painted_cells,
                                                self.args.panes
                                            )),
                                    ),
                            ),
                    ),
            )
    }
}

impl Drop for ProofView {
    fn drop(&mut self) {
        let mean_frame_ms = if self.frame_intervals.is_empty() {
            0.0
        } else {
            self.frame_intervals
                .iter()
                .map(Duration::as_secs_f64)
                .sum::<f64>()
                * 1000.0
                / self.frame_intervals.len() as f64
        };
        println!(
            "GPUI_METRIC frames={} painted_cells={} mean_frame_ms={mean_frame_ms:.3} workload={} panes={} scale={}",
            self.frame_count, self.painted_cells, self.workload, self.args.panes, self.args.scale
        );
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    validate_geometry(args.scale)?;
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

    let exit_after = Duration::from_millis(args.exit_after_ms);
    Application::new().run(move |cx: &mut App| {
        let open_args = args.clone();
        let exit_after = exit_after;
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(
                        px(1560.0_f32.min(TERMINAL_COLUMNS as f32 * CELL_WIDTH_PX as f32 + 300.0)),
                        px(980.0_f32.min(TERMINAL_ROWS as f32 * CELL_HEIGHT_PX as f32 + 160.0)),
                    ),
                    cx,
                ))),
                ..Default::default()
            },
            move |window, cx| {
                let entity = cx.new(|cx| ProofView::new(open_args, window, cx));
                window
                    .spawn(cx, async move |cx| {
                        gpui::Timer::after(exit_after).await;
                        let _ = cx.update(|_, cx| cx.quit());
                    })
                    .detach();
                entity
            },
        )
        .expect("open GPUI proof window");
        cx.activate(true);
    });
    Ok(())
}

fn gpui_color(color: termstead_ui_common::Rgba) -> gpui::Rgba {
    gpui::Rgba {
        r: f32::from(color.r) / 255.0,
        g: f32::from(color.g) / 255.0,
        b: f32::from(color.b) / 255.0,
        a: f32::from(color.a) / 255.0,
    }
}

fn terminal_colors(cell: &Cell) -> (Rgba, Rgba) {
    if cell.attrs.inverse {
        (cell.background, cell.foreground)
    } else {
        (cell.foreground, cell.background)
    }
}
