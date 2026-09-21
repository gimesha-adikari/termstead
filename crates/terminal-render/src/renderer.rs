use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, ContentMask, Font, FontFallbacks, FontFeatures, Hsla, Rgba, ShapedLine,
    StrikethroughStyle, TextRun, UnderlineStyle, Window, fill, font, point, px, size,
};
use terminal_core::{CellWire, ColorWire, CursorWire};

use crate::geometry::{CellPosition, GridGeometry};
use crate::model::{
    ATTR_BOLD, ATTR_DASHED_UNDERLINE, ATTR_DIM, ATTR_DOTTED_UNDERLINE, ATTR_DOUBLE_UNDERLINE,
    ATTR_HIDDEN, ATTR_INVERSE, ATTR_ITALIC, ATTR_STRIKEOUT, ATTR_UNDERCURL, ATTR_UNDERLINE,
    TerminalModel,
};

/// Default colors and font settings for the minimal terminal surface.
#[derive(Clone, Debug)]
pub struct TerminalRenderConfig {
    pub font_family: String,
    pub font_size: f32,
    /// Preferred fallback families. GPUI 0.2.2's Linux text backend currently
    /// delegates the actual fallback choice to Cosmic Text/fontdb.
    pub fallback_families: Vec<String>,
}

impl Default for TerminalRenderConfig {
    fn default() -> Self {
        Self {
            font_family: "DejaVu Sans Mono".to_owned(),
            font_size: 14.0,
            fallback_families: vec![
                "Noto Color Emoji".to_owned(),
                "Noto Sans Symbols 2".to_owned(),
                "DejaVu Sans".to_owned(),
            ],
        }
    }
}

/// The explicit terminal palette used to resolve wire colors.
#[derive(Clone, Debug)]
pub struct TerminalTheme {
    pub foreground: Rgba,
    pub background: Rgba,
    pub cursor: Rgba,
    pub selection: Rgba,
    pub palette: [Rgba; 256],
}

impl Default for TerminalTheme {
    fn default() -> Self {
        Self {
            foreground: rgb(0xd6deeb),
            background: rgb(0x0f141a),
            cursor: rgb(0x8bd5ff),
            selection: rgb(0x264f78),
            palette: ansi_palette(),
        }
    }
}

/// An inclusive terminal selection range. The production client does not add
/// selection gestures yet, but the renderer has a real selection layer so a
/// future terminal selection model can use it without changing paint order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SelectionRange {
    pub anchor: CellPosition,
    pub active: CellPosition,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct MetricsKey {
    font_size: u32,
    cell_width: u32,
    cell_height: u32,
    scale_factor: u32,
}

#[derive(Clone, Debug)]
struct TextRunSource {
    start_column: u16,
    columns: u16,
    text: String,
    font: Font,
    color: Hsla,
    underline: Option<UnderlineStyle>,
    strikethrough: Option<StrikethroughStyle>,
    attrs: u16,
    decoration_color: Hsla,
    contains_combining: bool,
}

#[derive(Clone, Debug)]
struct PreparedTextRun {
    start_column: u16,
    columns: u16,
    line: ShapedLine,
    attrs: u16,
    decoration_color: Hsla,
}

#[derive(Clone, Debug)]
struct BackgroundRun {
    start_column: u16,
    end_column: u16,
    color: Rgba,
}

#[derive(Clone, Debug, Default)]
struct PreparedRow {
    backgrounds: Vec<BackgroundRun>,
    text: Vec<PreparedTextRun>,
}

#[derive(Clone, Debug, Default)]
struct RowCache {
    rows: Vec<Option<PreparedRow>>,
    metrics_key: Option<MetricsKey>,
    total_rows_rebuilt: u64,
    total_shaped_runs: u64,
}

fn rows_requiring_rebuild<I>(row_count: u16, all_rows_dirty: bool, dirty_rows: I) -> Vec<u16>
where
    I: IntoIterator<Item = u16>,
{
    if all_rows_dirty {
        (0..row_count).collect()
    } else {
        dirty_rows
            .into_iter()
            .filter(|row| *row < row_count)
            .collect()
    }
}

/// Per-paint instrumentation. `rows_rebuilt == 0` for a cursor-only delta is
/// the important localized-update invariant.
#[derive(Clone, Copy, Debug, Default)]
pub struct PaintStats {
    pub rows_rebuilt: usize,
    pub shaped_runs: usize,
    pub fallback_runs: usize,
    pub emoji_glyphs: usize,
    pub painted_cells: usize,
    pub row_prepare_duration: Duration,
    pub paint_duration: Duration,
    pub cache_rows_rebuilt_total: u64,
    pub cache_shaped_runs_total: u64,
    pub cursor_painted: bool,
}

#[derive(Clone, Copy, Debug)]
struct TextMetrics {
    font_size: gpui::Pixels,
    cell_width: gpui::Pixels,
    cell_height: gpui::Pixels,
    baseline: gpui::Pixels,
}

/// A retained row-cache renderer. GPUI is used only here for shaping and low
/// level quads; terminal state remains in `TerminalModel`.
pub struct TerminalRenderer {
    config: TerminalRenderConfig,
    theme: TerminalTheme,
    base_font: Option<Font>,
    metrics: Option<TextMetrics>,
    cache: RowCache,
    cursor_phase: bool,
    selection: Option<SelectionRange>,
    last_stats: PaintStats,
}

impl TerminalRenderer {
    #[must_use]
    pub fn new(config: TerminalRenderConfig) -> Self {
        Self {
            config,
            theme: TerminalTheme::default(),
            base_font: None,
            metrics: None,
            cache: RowCache::default(),
            cursor_phase: true,
            selection: None,
            last_stats: PaintStats::default(),
        }
    }

    #[must_use]
    pub fn config(&self) -> &TerminalRenderConfig {
        &self.config
    }

    pub fn set_theme(&mut self, theme: TerminalTheme) {
        self.theme = theme;
        self.cache.metrics_key = None;
    }

    pub fn set_selection(&mut self, selection: Option<SelectionRange>) {
        self.selection = selection;
    }

    pub fn toggle_cursor_phase(&mut self) {
        self.cursor_phase = !self.cursor_phase;
    }

    pub fn set_cursor_phase(&mut self, visible: bool) {
        self.cursor_phase = visible;
    }

    #[must_use]
    pub fn cursor_phase(&self) -> bool {
        self.cursor_phase
    }

    #[must_use]
    pub fn last_stats(&self) -> PaintStats {
        self.last_stats
    }

    #[must_use]
    pub fn metrics(&self) -> Option<(f32, f32, f32)> {
        self.metrics.map(|metrics| {
            (
                f32::from(metrics.cell_width),
                f32::from(metrics.cell_height),
                f32::from(metrics.baseline),
            )
        })
    }

    /// Paint one terminal surface. The model's dirty set is consumed only
    /// after the corresponding rows have been prepared, and cursor-only state
    /// changes leave the retained text rows untouched.
    pub fn paint(
        &mut self,
        bounds: Bounds<gpui::Pixels>,
        model: &mut TerminalModel,
        window: &mut Window,
        cx: &mut App,
    ) -> PaintStats {
        let started = Instant::now();
        let metrics = self.ensure_metrics(window);
        let geometry = GridGeometry::new(
            model.size(),
            f32::from(metrics.cell_width),
            f32::from(metrics.cell_height),
        );
        let metrics_key = MetricsKey {
            font_size: f32::from(metrics.font_size).to_bits(),
            cell_width: f32::from(metrics.cell_width).to_bits(),
            cell_height: f32::from(metrics.cell_height).to_bits(),
            scale_factor: window.scale_factor().to_bits(),
        };
        let cache_invalid = self.cache.rows.len() != usize::from(model.size().rows)
            || self.cache.metrics_key != Some(metrics_key);
        if cache_invalid {
            self.cache
                .rows
                .resize_with(usize::from(model.size().rows), || None);
        }
        let dirty_rows = rows_requiring_rebuild(
            model.size().rows,
            cache_invalid || model.all_rows_dirty(),
            model.dirty_rows(),
        );
        let row_prepare_started = Instant::now();
        let mut shaped_runs = 0;
        let mut fallback_runs = 0;
        let mut emoji_glyphs = 0;
        let trace_fallbacks = std::env::var_os("TERMSTEAD_FONT_TRACE").is_some();
        let mut traced_font_ids = BTreeSet::new();
        for row in dirty_rows.iter().copied() {
            if let Some(cells) = model.row(row) {
                let prepared = self.prepare_row(cells, metrics, window);
                shaped_runs += prepared.text.len();
                for text in &prepared.text {
                    let expected_font_id = window
                        .text_system()
                        .resolve_font(&self.font_for(text.attrs));
                    for run in &text.line.runs {
                        if trace_fallbacks {
                            eprintln!(
                                "TERMSTEAD_FONT_RUN font_id={} expected_font_id={} glyphs={} emoji_glyphs={}",
                                run.font_id.0,
                                expected_font_id.0,
                                run.glyphs.len(),
                                run.glyphs.iter().filter(|glyph| glyph.is_emoji).count(),
                            );
                        }
                        if run.font_id != expected_font_id {
                            fallback_runs += 1;
                            if trace_fallbacks && traced_font_ids.insert(run.font_id.0) {
                                eprintln!(
                                    "TERMSTEAD_FONT_FALLBACK font_id={} expected_font_id={}",
                                    run.font_id.0, expected_font_id.0
                                );
                            }
                        }
                        emoji_glyphs += run.glyphs.iter().filter(|glyph| glyph.is_emoji).count();
                    }
                }
                if self.cache.rows.len() <= usize::from(row) {
                    self.cache.rows.resize_with(usize::from(row) + 1, || None);
                }
                self.cache.rows[usize::from(row)] = Some(prepared);
            }
        }
        self.cache.metrics_key = Some(metrics_key);
        self.cache.total_rows_rebuilt += dirty_rows.len() as u64;
        self.cache.total_shaped_runs += shaped_runs as u64;
        model.clear_dirty();

        let content_width = geometry
            .content_width()
            .min(f32::from(bounds.size.width))
            .max(0.0);
        let content_height = geometry
            .content_height()
            .min(f32::from(bounds.size.height))
            .max(0.0);
        let terminal_bounds = Bounds {
            origin: bounds.origin,
            size: size(px(content_width), px(content_height)),
        };
        let cursor_visible = model.cursor().visible
            && (!model.cursor().blinking || self.cursor_phase)
            && model.cursor().shape != 4;
        let mut painted_cells = 0;
        window.with_content_mask(
            Some(ContentMask {
                bounds: terminal_bounds,
            }),
            |window| {
                window.paint_quad(fill(terminal_bounds, self.theme.background));
                for (row_index, prepared_row) in self.cache.rows.iter().enumerate() {
                    let Some(prepared_row) = prepared_row else {
                        continue;
                    };
                    let row = row_index as u16;
                    for background in &prepared_row.backgrounds {
                        let start =
                            f32::from(background.start_column) * f32::from(metrics.cell_width);
                        let end = f32::from(background.end_column.saturating_add(1))
                            * f32::from(metrics.cell_width);
                        let background_bounds = Bounds {
                            origin: point(
                                bounds.origin.x + px(start),
                                bounds.origin.y
                                    + px(f32::from(row) * f32::from(metrics.cell_height)),
                            ),
                            size: size(px(end - start), metrics.cell_height),
                        };
                        window.paint_quad(fill(background_bounds, background.color));
                    }
                }
                paint_selection(
                    self.selection,
                    geometry,
                    bounds,
                    self.theme.selection,
                    window,
                );
                if cursor_visible {
                    paint_cursor_background(
                        model.cursor(),
                        geometry,
                        bounds,
                        self.theme.cursor,
                        window,
                    );
                }
                for (row_index, row) in self.cache.rows.iter().enumerate() {
                    let Some(row) = row else { continue };
                    for text in &row.text {
                        let origin = point(
                            bounds.origin.x
                                + px(f32::from(text.start_column) * f32::from(metrics.cell_width)),
                            bounds.origin.y + px(row_index as f32 * f32::from(metrics.cell_height)),
                        );
                        let _ = text.line.paint(origin, metrics.cell_height, window, cx);
                        paint_manual_decorations(text, origin, metrics, window);
                        painted_cells += usize::from(text.columns);
                    }
                }
                if cursor_visible && model.cursor().shape == 3 {
                    paint_hollow_cursor(
                        model.cursor(),
                        geometry,
                        bounds,
                        self.theme.cursor,
                        window,
                    );
                }
                if cursor_visible && matches!(model.cursor().shape, 1 | 2) {
                    paint_line_cursor(model.cursor(), geometry, bounds, self.theme.cursor, window);
                }
            },
        );

        let cursor_painted = cursor_visible && matches!(model.cursor().shape, 0..=3);
        let stats = PaintStats {
            rows_rebuilt: dirty_rows.len(),
            shaped_runs,
            fallback_runs,
            emoji_glyphs,
            painted_cells,
            row_prepare_duration: row_prepare_started.elapsed(),
            paint_duration: started.elapsed(),
            cache_rows_rebuilt_total: self.cache.total_rows_rebuilt,
            cache_shaped_runs_total: self.cache.total_shaped_runs,
            cursor_painted,
        };
        self.last_stats = stats;
        stats
    }

    fn ensure_metrics(&mut self, window: &mut Window) -> TextMetrics {
        if let Some(metrics) = self.metrics {
            return metrics;
        }
        let mut base_font = font(self.config.font_family.clone());
        base_font.features = terminal_font_features();
        base_font.fallbacks = Some(FontFallbacks::from_fonts(
            self.config.fallback_families.clone(),
        ));
        let font_id = window.text_system().resolve_font(&base_font);
        let font_size = px(self.config.font_size.max(8.0));
        let cell_width = window
            .text_system()
            .ch_advance(font_id, font_size)
            .unwrap_or(px(self.config.font_size * 0.6));
        let ascent = window.text_system().ascent(font_id, font_size);
        let descent = window.text_system().descent(font_id, font_size);
        let cell_height = px((f32::from(ascent) + f32::from(descent) + 2.0)
            .ceil()
            .max(self.config.font_size * 1.15));
        let baseline = window
            .text_system()
            .baseline_offset(font_id, font_size, cell_height);
        let metrics = TextMetrics {
            font_size,
            cell_width,
            cell_height,
            baseline,
        };
        if std::env::var_os("TERMSTEAD_RENDER_TRACE").is_some() {
            eprintln!(
                "TERMSTEAD_RENDER_METRICS font_id={} font_size={:.3} cell_width={:.3} cell_height={:.3} baseline={:.3} scale_factor={:.3}",
                font_id.0,
                f32::from(font_size),
                f32::from(cell_width),
                f32::from(cell_height),
                f32::from(baseline),
                window.scale_factor(),
            );
        }
        self.base_font = Some(base_font);
        self.metrics = Some(metrics);
        metrics
    }

    fn prepare_row(
        &self,
        cells: &[CellWire],
        metrics: TextMetrics,
        window: &mut Window,
    ) -> PreparedRow {
        let mut prepared = PreparedRow::default();
        for (column, cell) in cells.iter().enumerate() {
            let color = self.resolve_color(&cell.bg, self.theme.background);
            let color = if cell.attrs & ATTR_INVERSE != 0 {
                self.resolve_color(&cell.fg, self.theme.foreground)
            } else {
                color
            };
            let column = column as u16;
            if let Some(previous) = prepared.backgrounds.last_mut()
                && previous.end_column.saturating_add(1) == column
                && previous.color == color
            {
                previous.end_column = column;
            } else {
                prepared.backgrounds.push(BackgroundRun {
                    start_column: column,
                    end_column: column,
                    color,
                });
            }
        }

        let mut current: Option<TextRunSource> = None;
        for (column, cell) in cells.iter().enumerate() {
            if cell.width == 0 {
                continue;
            }
            let display_text = display_text(cell);
            if display_text.is_empty() || cell.attrs & ATTR_HIDDEN != 0 {
                if let Some(source) = current.take() {
                    prepared.text.push(shape_run(source, metrics, window));
                }
                continue;
            }
            let (foreground, _background) = self.colors(cell);
            let font = self.font_for(cell.attrs);
            let decoration_color = cell
                .underline_color
                .as_ref()
                .map(|color| self.resolve_color(color, foreground))
                .unwrap_or(foreground)
                .into();
            let underline = if cell.attrs & (ATTR_UNDERLINE | ATTR_UNDERCURL) != 0 {
                Some(UnderlineStyle {
                    thickness: px(1.0),
                    color: Some(decoration_color),
                    wavy: cell.attrs & ATTR_UNDERCURL != 0,
                })
            } else {
                None
            };
            let strikethrough = (cell.attrs & ATTR_STRIKEOUT != 0).then_some(StrikethroughStyle {
                thickness: px(1.0),
                color: Some(decoration_color),
            });
            let source = TextRunSource {
                start_column: column as u16,
                columns: u16::from(cell.width),
                text: display_text,
                font,
                color: foreground.into(),
                underline,
                strikethrough,
                attrs: cell.attrs,
                decoration_color,
                contains_combining: !cell.zero_width.is_empty(),
            };
            let can_group = cell.width == 1
                && current
                    .as_ref()
                    .is_some_and(|previous| can_group_text(previous, &source));
            if can_group {
                if let Some(previous) = current.as_mut() {
                    previous.text.push_str(&source.text);
                    previous.columns += 1;
                }
            } else {
                if let Some(previous) = current.take() {
                    prepared.text.push(shape_run(previous, metrics, window));
                }
                current = Some(source);
            }
            if cell.width == 2 {
                if let Some(source) = current.take() {
                    prepared.text.push(shape_run(source, metrics, window));
                }
            }
        }
        if let Some(source) = current {
            prepared.text.push(shape_run(source, metrics, window));
        }
        prepared
    }

    fn colors(&self, cell: &CellWire) -> (Rgba, Rgba) {
        let foreground = self.resolve_color(&cell.fg, self.theme.foreground);
        let background = self.resolve_color(&cell.bg, self.theme.background);
        let (mut foreground, background) = if cell.attrs & ATTR_INVERSE != 0 {
            (background, foreground)
        } else {
            (foreground, background)
        };
        if cell.attrs & ATTR_DIM != 0 {
            foreground = dim(foreground);
        }
        (foreground, background)
    }

    fn resolve_color(&self, color: &ColorWire, default: Rgba) -> Rgba {
        match color {
            ColorWire::Default => default,
            ColorWire::Indexed(index) => self.theme.palette[usize::from(*index)],
            ColorWire::Rgb { r, g, b } => Rgba {
                r: f32::from(*r) / 255.0,
                g: f32::from(*g) / 255.0,
                b: f32::from(*b) / 255.0,
                a: 1.0,
            },
        }
    }

    fn font_for(&self, attrs: u16) -> Font {
        let mut font = self
            .base_font
            .clone()
            .unwrap_or_else(|| font("DejaVu Sans Mono"));
        if attrs & ATTR_BOLD != 0 {
            font = font.bold();
        }
        if attrs & ATTR_ITALIC != 0 {
            font = font.italic();
        }
        font
    }
}

fn shape_run(source: TextRunSource, metrics: TextMetrics, window: &mut Window) -> PreparedTextRun {
    let force_width = forced_cell_width(&source.text, source.columns, metrics.cell_width);
    let run = TextRun {
        len: source.text.len(),
        font: source.font,
        color: source.color,
        background_color: None,
        underline: source.underline,
        strikethrough: source.strikethrough,
    };
    let line =
        window
            .text_system()
            .shape_line(source.text.into(), metrics.font_size, &[run], force_width);
    PreparedTextRun {
        start_column: source.start_column,
        columns: source.columns,
        line,
        attrs: source.attrs,
        decoration_color: source.decoration_color,
    }
}

fn can_group_text(previous: &TextRunSource, source: &TextRunSource) -> bool {
    previous.start_column + previous.columns == source.start_column
        && previous.font == source.font
        && previous.color == source.color
        && previous.underline == source.underline
        && previous.strikethrough == source.strikethrough
        && previous.decoration_color == source.decoration_color
        && previous.attrs == source.attrs
        && !previous.contains_combining
        && !source.contains_combining
}

fn terminal_font_features() -> FontFeatures {
    // GPUI 0.2.2's convenience method only disables `calt`. Explicitly turn
    // off the common optional ligature features as well; Linux GPUI forwards
    // these tags to Cosmic Text/fontdb. Required ligatures remain font-owned.
    FontFeatures(Arc::new(vec![
        ("calt".to_owned(), 0),
        ("clig".to_owned(), 0),
        ("dlig".to_owned(), 0),
        ("liga".to_owned(), 0),
    ]))
}

fn display_text(cell: &CellWire) -> String {
    let mut text = String::new();
    if !cell.base.is_control() {
        text.push(cell.base);
    } else if cell.base != '\0' {
        text.push(' ');
    }
    for character in &cell.zero_width {
        text.push(*character);
    }
    text
}

fn paint_selection(
    selection: Option<SelectionRange>,
    geometry: GridGeometry,
    bounds: Bounds<gpui::Pixels>,
    color: Rgba,
    window: &mut Window,
) {
    let Some(selection) = selection else { return };
    let (start, end) = ordered_positions(selection.anchor, selection.active);
    for row in start.row..=end.row {
        let first = if row == start.row { start.column } else { 0 };
        let last = if row == end.row {
            end.column
        } else {
            geometry.columns.saturating_sub(1)
        };
        if first > last {
            continue;
        }
        let x = f32::from(first) * geometry.cell_width;
        let width = f32::from(last - first + 1) * geometry.cell_width;
        let rect = Bounds {
            origin: point(
                bounds.origin.x + px(x),
                bounds.origin.y + px(f32::from(row) * geometry.cell_height),
            ),
            size: size(px(width), px(geometry.cell_height)),
        };
        window.paint_quad(fill(rect, color));
    }
}

fn paint_cursor_background(
    cursor: &CursorWire,
    geometry: GridGeometry,
    bounds: Bounds<gpui::Pixels>,
    color: Rgba,
    window: &mut Window,
) {
    if cursor.shape != 0 {
        return;
    }
    let Some(rect) = cursor_rect(cursor.clone(), geometry, bounds) else {
        return;
    };
    window.paint_quad(fill(rect, color));
}

fn paint_hollow_cursor(
    cursor: &CursorWire,
    geometry: GridGeometry,
    bounds: Bounds<gpui::Pixels>,
    color: Rgba,
    window: &mut Window,
) {
    let Some(rect) = cursor_rect(cursor.clone(), geometry, bounds) else {
        return;
    };
    let thickness = px(1.0);
    window.paint_quad(fill(
        Bounds {
            origin: rect.origin,
            size: size(rect.size.width, thickness),
        },
        color,
    ));
    window.paint_quad(fill(
        Bounds {
            origin: point(rect.origin.x, rect.origin.y + rect.size.height - thickness),
            size: size(rect.size.width, thickness),
        },
        color,
    ));
    window.paint_quad(fill(
        Bounds {
            origin: rect.origin,
            size: size(thickness, rect.size.height),
        },
        color,
    ));
    window.paint_quad(fill(
        Bounds {
            origin: point(rect.origin.x + rect.size.width - thickness, rect.origin.y),
            size: size(thickness, rect.size.height),
        },
        color,
    ));
}

fn paint_line_cursor(
    cursor: &CursorWire,
    geometry: GridGeometry,
    bounds: Bounds<gpui::Pixels>,
    color: Rgba,
    window: &mut Window,
) {
    let Some(cell) = geometry.cell_rect(cursor.column, cursor.row) else {
        return;
    };
    let thickness = px(2.0);
    let (x, y, width, height) = if cursor.shape == 1 {
        (
            cell.x,
            cell.y + cell.height - f32::from(thickness),
            cell.width,
            f32::from(thickness),
        )
    } else {
        (cell.x, cell.y, f32::from(thickness), cell.height)
    };
    window.paint_quad(fill(
        Bounds {
            origin: point(bounds.origin.x + px(x), bounds.origin.y + px(y)),
            size: size(px(width), px(height)),
        },
        color,
    ));
}

/// Return the cursor rectangle for hit testing and IME candidate placement.
#[must_use]
pub fn cursor_rect(
    cursor: CursorWire,
    geometry: GridGeometry,
    bounds: Bounds<gpui::Pixels>,
) -> Option<Bounds<gpui::Pixels>> {
    let cell = geometry.cell_rect(cursor.column, cursor.row)?;
    Some(Bounds {
        origin: point(bounds.origin.x + px(cell.x), bounds.origin.y + px(cell.y)),
        size: size(px(cell.width), px(cell.height)),
    })
}

fn paint_manual_decorations(
    text: &PreparedTextRun,
    origin: gpui::Point<gpui::Pixels>,
    metrics: TextMetrics,
    window: &mut Window,
) {
    let width = px(f32::from(text.columns) * f32::from(metrics.cell_width));
    let y = origin.y + metrics.baseline;
    let left = origin.x;
    let right = origin.x + width;
    let underline_y = y + px(1.0);
    if text.attrs & ATTR_DOUBLE_UNDERLINE != 0 {
        for offset in [0.0, 2.0] {
            window.paint_quad(fill(
                Bounds {
                    origin: point(left, underline_y + px(offset)),
                    size: size(width, px(1.0)),
                },
                text.decoration_color,
            ));
        }
    } else if text.attrs & ATTR_DOTTED_UNDERLINE != 0 {
        paint_dashed_line(left, right, underline_y, 1.0, text.decoration_color, window);
    } else if text.attrs & ATTR_DASHED_UNDERLINE != 0 {
        paint_dashed_line(left, right, underline_y, 3.0, text.decoration_color, window);
    }
}

fn paint_dashed_line(
    left: gpui::Pixels,
    right: gpui::Pixels,
    y: gpui::Pixels,
    dash: f32,
    color: Hsla,
    window: &mut Window,
) {
    let mut x = f32::from(left);
    let end = f32::from(right);
    let step = (dash * 2.0).max(2.0);
    while x < end {
        let width = dash.min(end - x);
        window.paint_quad(fill(
            Bounds {
                origin: point(px(x), y),
                size: size(px(width), px(1.0)),
            },
            color,
        ));
        x += step;
    }
}

fn ordered_positions(a: CellPosition, b: CellPosition) -> (CellPosition, CellPosition) {
    if (a.row, a.column) <= (b.row, b.column) {
        (a, b)
    } else {
        (b, a)
    }
}

fn rgb(hex: u32) -> Rgba {
    gpui::Rgba {
        r: ((hex >> 16) & 0xff) as f32 / 255.0,
        g: ((hex >> 8) & 0xff) as f32 / 255.0,
        b: (hex & 0xff) as f32 / 255.0,
        a: 1.0,
    }
}

fn dim(color: Rgba) -> Rgba {
    Rgba {
        r: color.r * 0.66,
        g: color.g * 0.66,
        b: color.b * 0.66,
        a: color.a,
    }
}

fn ansi_palette() -> [Rgba; 256] {
    let mut palette = [rgb(0x000000); 256];
    let base = [
        0x000000, 0xcd0000, 0x00cd00, 0xcdcd00, 0x0000ee, 0xcd00cd, 0x00cdcd, 0xe5e5e5, 0x7f7f7f,
        0xff0000, 0x00ff00, 0xffff00, 0x5c5cff, 0xff00ff, 0x00ffff, 0xffffff,
    ];
    for (index, color) in base.into_iter().enumerate() {
        palette[index] = rgb(color);
    }
    let levels = [0, 95, 135, 175, 215, 255];
    for index in 0..216 {
        let red = levels[index / 36];
        let green = levels[(index / 6) % 6];
        let blue = levels[index % 6];
        palette[16 + index] = Rgba {
            r: red as f32 / 255.0,
            g: green as f32 / 255.0,
            b: blue as f32 / 255.0,
            a: 1.0,
        };
    }
    for index in 0..24 {
        let value = 8 + index * 10;
        palette[232 + index] = Rgba {
            r: value as f32 / 255.0,
            g: value as f32 / 255.0,
            b: value as f32 / 255.0,
            a: 1.0,
        };
    }
    palette
}

fn should_force_cell_width(text: &str, columns: u16) -> bool {
    text.chars().count() == usize::from(columns)
}

fn forced_cell_width(text: &str, columns: u16, cell_width: gpui::Pixels) -> Option<gpui::Pixels> {
    // GPUI's `force_width` is the advance assigned to each glyph, not the
    // total width of the shaped run.
    should_force_cell_width(text, columns).then_some(cell_width)
}

#[cfg(test)]
mod tests {
    use super::{
        TextRunSource, can_group_text, forced_cell_width, rows_requiring_rebuild,
        should_force_cell_width, terminal_font_features,
    };
    use gpui::{Hsla, UnderlineStyle, font, px};

    fn source(start_column: u16, contains_combining: bool, attrs: u16) -> TextRunSource {
        TextRunSource {
            start_column,
            columns: 1,
            text: String::new(),
            font: font("test"),
            color: Hsla::default(),
            underline: None::<UnderlineStyle>,
            strikethrough: None,
            attrs,
            decoration_color: Hsla::default(),
            contains_combining,
        }
    }

    #[test]
    fn row_rebuild_plan_is_localized() {
        assert_eq!(
            rows_requiring_rebuild(24, false, [7]),
            vec![7],
            "single-row delta rebuilds only its row"
        );
        assert_eq!(
            rows_requiring_rebuild(24, false, [2, 10, 11]),
            vec![2, 10, 11],
            "multi-row delta rebuilds only changed rows"
        );
        assert!(
            rows_requiring_rebuild(24, false, std::iter::empty()).is_empty(),
            "cursor-only update does not rebuild text rows"
        );
    }

    #[test]
    fn full_snapshot_rebuild_plan_covers_every_row() {
        assert_eq!(rows_requiring_rebuild(3, true, [1]), vec![0, 1, 2]);
    }

    #[test]
    fn combining_and_wide_runs_do_not_force_glyph_index_spacing() {
        assert!(should_force_cell_width("abc", 3));
        assert!(!should_force_cell_width("é", 1));
        assert!(!should_force_cell_width("界", 2));
    }

    #[test]
    fn forced_width_is_one_cell_per_glyph_not_the_full_run_width() {
        let cell_width = px(8.375);
        assert_eq!(forced_cell_width("abc", 3, cell_width), Some(cell_width));
        assert_eq!(forced_cell_width("界", 2, cell_width), None);
    }

    #[test]
    fn combining_cells_are_boundaries_between_terminal_text_runs() {
        let plain = source(0, false, 0);
        let combining = source(1, true, 0);
        let following = source(1, false, 0);
        assert!(!can_group_text(&plain, &combining));
        assert!(!can_group_text(&combining, &source(2, false, 0)));
        assert!(can_group_text(&plain, &following));
        assert!(!can_group_text(&plain, &source(1, false, 1)));
    }

    #[test]
    fn terminal_font_features_disable_optional_ligatures_explicitly() {
        assert_eq!(
            terminal_font_features().tag_value_list(),
            [
                ("calt".to_owned(), 0),
                ("clig".to_owned(), 0),
                ("dlig".to_owned(), 0),
                ("liga".to_owned(), 0),
            ]
        );
    }
}
