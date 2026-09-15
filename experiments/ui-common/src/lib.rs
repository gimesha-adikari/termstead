#![forbid(unsafe_code)]

use std::fmt::{self, Display, Formatter};
use std::path::Path;

use terminal_core::{
    AttachSessionRequest, AttachSessionResponse, DeltaSyncResponse, DetachSessionRequest,
    DetachSessionResponse, FullSnapshot, ListSessionsRequest, ListSessionsResponse,
    RequestDeltasRequest, SessionId, SnapshotRequest, SnapshotResponse,
};
use terminal_ipc::{Client, ClientError, MessageKind};

pub const TERMINAL_COLUMNS: usize = 160;
pub const TERMINAL_ROWS: usize = 50;
pub const CELL_WIDTH_PX: u32 = 8;
pub const CELL_HEIGHT_PX: u32 = 16;
pub const UI_SCALE_FACTORS: [f32; 4] = [1.0, 1.25, 1.5, 2.0];
pub const LIST_ROWS: usize = 10_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Cell {
    pub base: char,
    pub combining: String,
    pub foreground: Rgba,
    pub background: Rgba,
    pub attrs: CellAttrs,
    pub width: u8,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CellAttrs {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
    pub strikethrough: bool,
}

impl Cell {
    fn blank() -> Self {
        Self {
            base: ' ',
            combining: String::new(),
            foreground: Rgba::new(214, 219, 230),
            background: Rgba::new(15, 18, 26),
            attrs: CellAttrs::default(),
            width: 1,
        }
    }

    pub fn display_text(&self) -> String {
        let mut text = String::new();
        text.push(self.base);
        text.push_str(&self.combining);
        text
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cursor {
    pub row: usize,
    pub column: usize,
    pub visible: bool,
    pub blinking: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalGrid {
    pub columns: usize,
    pub rows: usize,
    pub cells: Vec<Cell>,
    pub cursor: Cursor,
    pub title: String,
    pub revision: u64,
}

impl TerminalGrid {
    #[must_use]
    pub fn deterministic() -> Self {
        let mut grid = Self {
            columns: TERMINAL_COLUMNS,
            rows: TERMINAL_ROWS,
            cells: vec![Cell::blank(); TERMINAL_COLUMNS * TERMINAL_ROWS],
            cursor: Cursor {
                row: 4,
                column: 12,
                visible: true,
                blinking: true,
            },
            title: "Termstead renderer proof".to_owned(),
            revision: 1,
        };

        let lines = [
            "Termstead terminal renderer proof — ASCII + Unicode",
            "wide: 界界  combining: e\u{301}  box: ┌─┬─┐  power:   nerd: 󰆍",
            "fallback: é λ 中 日本語  emoji: 🦀 🚀  style corpus follows",
            "styles: bold italic underline inverse  |  viewport 160×50",
            "delta path: background runs → glyph runs → decorations → cursor",
        ];
        for (row, line) in lines.into_iter().enumerate() {
            grid.put_text(
                row,
                2,
                line,
                Rgba::new(214, 219, 230),
                Rgba::new(15, 18, 26),
            );
        }
        grid.put_text(
            6,
            2,
            "selection and cursor geometry remain cell-aligned at 100/125/150/200%",
            Rgba::new(127, 194, 255),
            Rgba::new(15, 18, 26),
        );
        if let Some(cell) = grid.cell_mut(2, 10) {
            cell.attrs = CellAttrs {
                bold: true,
                italic: false,
                underline: true,
                inverse: false,
                strikethrough: false,
            };
        }
        if let Some(cell) = grid.cell_mut(2, 18) {
            cell.attrs = CellAttrs {
                bold: false,
                italic: true,
                underline: false,
                inverse: false,
                strikethrough: false,
            };
        }
        if let Some(cell) = grid.cell_mut(2, 28) {
            cell.attrs = CellAttrs {
                bold: false,
                italic: false,
                underline: true,
                inverse: false,
                strikethrough: true,
            };
        }
        if let Some(cell) = grid.cell_mut(2, 38) {
            cell.attrs = CellAttrs {
                bold: false,
                italic: false,
                underline: false,
                inverse: true,
                strikethrough: false,
            };
        }
        grid
    }

    fn put_text(&mut self, row: usize, column: usize, text: &str, fg: Rgba, bg: Rgba) {
        let mut current_column = column;
        for character in text.chars() {
            if current_column >= self.columns || row >= self.rows {
                break;
            }
            if is_combining(character) {
                if current_column > 0 {
                    let index = self.index(row, current_column - 1);
                    self.cells[index].combining.push(character);
                }
                continue;
            }
            let width = if is_wide(character) { 2 } else { 1 };
            if current_column + width as usize > self.columns {
                break;
            }
            let index = self.index(row, current_column);
            self.cells[index] = Cell {
                base: character,
                combining: String::new(),
                foreground: fg,
                background: bg,
                attrs: CellAttrs::default(),
                width,
            };
            if width == 2 {
                let continuation_index = self.index(row, current_column + 1);
                self.cells[continuation_index] = Cell {
                    base: ' ',
                    combining: String::new(),
                    foreground: fg,
                    background: bg,
                    attrs: CellAttrs::default(),
                    width: 0,
                };
            }
            current_column += width as usize;
        }
    }

    fn index(&self, row: usize, column: usize) -> usize {
        row * self.columns + column
    }

    #[must_use]
    pub fn cell(&self, row: usize, column: usize) -> &Cell {
        &self.cells[self.index(row, column)]
    }

    fn cell_mut(&mut self, row: usize, column: usize) -> Option<&mut Cell> {
        if row >= self.rows || column >= self.columns {
            return None;
        }
        let index = self.index(row, column);
        self.cells.get_mut(index)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Workload {
    Idle,
    SingleCell,
    OneRow,
    MultipleRows,
    FullScreen,
    Scroll,
    Flood,
}

impl Workload {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "idle" => Some(Self::Idle),
            "single-cell" => Some(Self::SingleCell),
            "one-row" => Some(Self::OneRow),
            "multiple-rows" => Some(Self::MultipleRows),
            "full-screen" => Some(Self::FullScreen),
            "scroll" => Some(Self::Scroll),
            "flood" => Some(Self::Flood),
            _ => None,
        }
    }
}

impl Display for Workload {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Idle => "idle",
            Self::SingleCell => "single-cell",
            Self::OneRow => "one-row",
            Self::MultipleRows => "multiple-rows",
            Self::FullScreen => "full-screen",
            Self::Scroll => "scroll",
            Self::Flood => "flood",
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CellRect {
    pub column: usize,
    pub row: usize,
    pub columns: usize,
    pub rows: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaintPlan {
    pub full_redraw: bool,
    pub clipped: bool,
    pub painted_cells: usize,
    pub background_runs: usize,
    pub glyph_runs: usize,
    pub decoration_count: usize,
    pub selection_count: usize,
    pub cursor_count: usize,
    pub dirty_rects: Vec<CellRect>,
}

impl PaintPlan {
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            full_redraw: false,
            clipped: true,
            painted_cells: 0,
            background_runs: 0,
            glyph_runs: 0,
            decoration_count: 0,
            selection_count: 0,
            cursor_count: 0,
            dirty_rects: Vec::new(),
        }
    }
}

#[must_use]
pub fn build_render_plan(
    grid: &TerminalGrid,
    workload: Workload,
    first_frame: bool,
    panes: usize,
    hidden_terminals: usize,
) -> PaintPlan {
    let mut plan = PaintPlan::empty();
    if hidden_terminals > 0 {
        // Hidden terminal models are deliberately not traversed or rendered.
        plan.clipped = true;
    }

    let mut rects = match workload {
        Workload::Idle => Vec::new(),
        Workload::SingleCell => vec![CellRect {
            column: 8,
            row: 4,
            columns: 1,
            rows: 1,
        }],
        Workload::OneRow => vec![CellRect {
            column: 0,
            row: 9,
            columns: grid.columns,
            rows: 1,
        }],
        Workload::MultipleRows => vec![CellRect {
            column: 0,
            row: 8,
            columns: grid.columns,
            rows: 5,
        }],
        Workload::FullScreen | Workload::Scroll | Workload::Flood => vec![CellRect {
            column: 0,
            row: 0,
            columns: grid.columns,
            rows: grid.rows,
        }],
    };
    if first_frame {
        rects = vec![CellRect {
            column: 0,
            row: 0,
            columns: grid.columns,
            rows: grid.rows,
        }];
        plan.full_redraw = true;
    }
    plan.dirty_rects = rects;
    if hidden_terminals > 0 {
        return plan;
    }

    let pane_count = panes.clamp(1, 4);
    for pane in 0..pane_count {
        let pane_column_offset = if pane_count == 1 {
            0
        } else {
            (pane % 2) * (grid.columns / 2)
        };
        let pane_row_offset = if pane_count <= 2 {
            0
        } else {
            (pane / 2) * (grid.rows / 2)
        };
        for rect in &plan.dirty_rects {
            let max_row = (rect.row + rect.rows).min(grid.rows);
            let max_column = (rect.column + rect.columns).min(grid.columns);
            for row in rect.row..max_row {
                let mut previous_background = None;
                let mut previous_glyph = None;
                for column in rect.column..max_column {
                    let source_row = (row + pane_row_offset).min(grid.rows - 1);
                    let source_column = (column + pane_column_offset).min(grid.columns - 1);
                    let cell = grid.cell(source_row, source_column);
                    plan.painted_cells += 1;
                    if previous_background != Some(cell.background) {
                        plan.background_runs += 1;
                        previous_background = Some(cell.background);
                    }
                    let glyph_key = (cell.foreground, cell.attrs, cell.width);
                    if previous_glyph != Some(glyph_key) {
                        plan.glyph_runs += 1;
                        previous_glyph = Some(glyph_key);
                    }
                    if cell.attrs.bold
                        || cell.attrs.italic
                        || cell.attrs.underline
                        || cell.attrs.inverse
                        || cell.attrs.strikethrough
                    {
                        plan.decoration_count += 1;
                    }
                }
            }
        }
    }
    plan.cursor_count = 1;
    plan.selection_count = if matches!(workload, Workload::Scroll) {
        1
    } else {
        0
    };
    plan
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[must_use]
pub fn cell_pixel_rect(column: usize, row: usize, scale: f32) -> PixelRect {
    let scale = f64::from(scale);
    let x0 = (column as f64 * f64::from(CELL_WIDTH_PX) * scale).round() as u32;
    let y0 = (row as f64 * f64::from(CELL_HEIGHT_PX) * scale).round() as u32;
    let x1 = ((column + 1) as f64 * f64::from(CELL_WIDTH_PX) * scale).round() as u32;
    let y1 = ((row + 1) as f64 * f64::from(CELL_HEIGHT_PX) * scale).round() as u32;
    PixelRect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    }
}

pub fn validate_geometry(scale: f32) -> Result<(), String> {
    if !UI_SCALE_FACTORS.contains(&scale) {
        return Err(format!("unsupported proof scale {scale}"));
    }
    for row in [0, 1, TERMINAL_ROWS - 1] {
        for column in [0, 1, TERMINAL_COLUMNS - 1] {
            let rect = cell_pixel_rect(column, row, scale);
            if rect.width == 0 || rect.height == 0 {
                return Err(format!("zero-sized cell at {column},{row} scale={scale}"));
            }
        }
    }
    for column in 0..TERMINAL_COLUMNS - 1 {
        let left = cell_pixel_rect(column, 0, scale);
        let right = cell_pixel_rect(column + 1, 0, scale);
        if left.x + left.width != right.x {
            return Err(format!("horizontal gap at column {column} scale={scale}"));
        }
    }
    for row in 0..TERMINAL_ROWS - 1 {
        let top = cell_pixel_rect(0, row, scale);
        let bottom = cell_pixel_rect(0, row + 1, scale);
        if top.y + top.height != bottom.y {
            return Err(format!("vertical gap at row {row} scale={scale}"));
        }
    }
    Ok(())
}

#[must_use]
pub fn raster_dimensions(scale: f32) -> (u32, u32) {
    let width = (f64::from(TERMINAL_COLUMNS as u32) * f64::from(CELL_WIDTH_PX) * f64::from(scale))
        .round() as u32;
    let height = (f64::from(TERMINAL_ROWS as u32) * f64::from(CELL_HEIGHT_PX) * f64::from(scale))
        .round() as u32;
    (width, height)
}

#[must_use]
pub fn rasterize_terminal(
    grid: &TerminalGrid,
    scale: f32,
    selection: Option<CellRect>,
) -> (u32, u32, Vec<u8>) {
    let (width, height) = raster_dimensions(scale);
    let mut pixels = vec![0_u8; width as usize * height as usize * 4];
    for row in 0..grid.rows {
        for column in 0..grid.columns {
            let cell = grid.cell(row, column);
            let rect = cell_pixel_rect(column, row, scale);
            let (mut foreground, mut background) = (cell.foreground, cell.background);
            if cell.attrs.inverse {
                std::mem::swap(&mut foreground, &mut background);
            }
            let selected = selection.is_some_and(|selection| {
                row >= selection.row
                    && row < selection.row + selection.rows
                    && column >= selection.column
                    && column < selection.column + selection.columns
            });
            if selected {
                background = Rgba::new(38, 79, 120);
            }
            fill_rect(&mut pixels, width, rect, background);
            if cell.width == 0 {
                continue;
            }
            // This is a deterministic proof rasterizer, not a product font stack. It makes
            // geometry, clipping, selection, and batching observable without adding a font
            // dependency to the framework comparison. GPUI additionally exercises real shaping.
            draw_proof_glyph(
                &mut pixels,
                width,
                rect,
                cell.base,
                foreground,
                cell.attrs,
                scale,
            );
            if cell.attrs.underline {
                let underline = PixelRect {
                    x: rect.x,
                    y: rect.y + rect.height.saturating_sub((scale * 2.0).round() as u32 + 1),
                    width: rect.width,
                    height: (scale * 1.0).round().max(1.0) as u32,
                };
                fill_rect(&mut pixels, width, underline, foreground);
            }
            if cell.attrs.strikethrough {
                let strike = PixelRect {
                    x: rect.x,
                    y: rect.y + rect.height / 2,
                    width: rect.width,
                    height: (scale * 1.0).round().max(1.0) as u32,
                };
                fill_rect(&mut pixels, width, strike, foreground);
            }
        }
    }
    if grid.cursor.visible && grid.cursor.row < grid.rows && grid.cursor.column < grid.columns {
        let cursor = cell_pixel_rect(grid.cursor.column, grid.cursor.row, scale);
        let cursor_rect = PixelRect {
            x: cursor.x,
            y: cursor.y,
            width: (scale * 2.0).round().max(1.0) as u32,
            height: cursor.height,
        };
        fill_rect(&mut pixels, width, cursor_rect, Rgba::new(127, 194, 255));
    }
    (width, height, pixels)
}

fn fill_rect(pixels: &mut [u8], width: u32, rect: PixelRect, color: Rgba) {
    for y in rect.y..rect.y.saturating_add(rect.height) {
        for x in rect.x..rect.x.saturating_add(rect.width) {
            if x >= width {
                continue;
            }
            let index = ((y * width + x) * 4) as usize;
            if index + 3 >= pixels.len() {
                continue;
            }
            pixels[index..index + 4].copy_from_slice(&[color.r, color.g, color.b, color.a]);
        }
    }
}

fn draw_proof_glyph(
    pixels: &mut [u8],
    width: u32,
    rect: PixelRect,
    character: char,
    color: Rgba,
    attrs: CellAttrs,
    scale: f32,
) {
    if character == ' ' {
        return;
    }
    let glyph_width = rect.width.saturating_sub((scale * 2.0).round() as u32);
    let glyph_height = rect.height.saturating_sub((scale * 4.0).round() as u32);
    let strokes = if character.is_ascii() {
        ascii_glyph(character)
    } else {
        [[1_u8; 5]; 7]
    };
    let stroke_width = (glyph_width / 5).max(1);
    let stroke_height = (glyph_height / 7).max(1);
    for (glyph_row, pattern) in strokes.iter().enumerate() {
        for (glyph_column, enabled) in pattern.iter().enumerate() {
            if *enabled == 0 {
                continue;
            }
            let italic_offset = if attrs.italic {
                ((6 - glyph_row) as f32 * scale).round() as u32
            } else {
                0
            };
            let x = rect
                .x
                .saturating_add(italic_offset)
                .saturating_add(glyph_column as u32 * stroke_width)
                .saturating_add(stroke_width / 2);
            let y = rect.y + (glyph_row as u32 * stroke_height) + stroke_height / 2;
            let mut stroke = PixelRect {
                x,
                y,
                width: stroke_width.min(rect.x + rect.width - x),
                height: stroke_height.min(rect.y + rect.height - y),
            };
            if attrs.bold {
                stroke.width = stroke.width.saturating_add(1);
            }
            fill_rect(pixels, width, stroke, color);
        }
    }
}

fn ascii_glyph(character: char) -> [[u8; 5]; 7] {
    let bits = character as u8;
    let mut glyph = [[0_u8; 5]; 7];
    for (row, glyph_row) in glyph.iter_mut().enumerate() {
        let rotated = bits.rotate_left(row as u32);
        for (column, cell) in glyph_row.iter_mut().enumerate() {
            *cell = (rotated >> column) & 1;
        }
    }
    glyph
}

#[must_use]
pub fn virtual_rows(start: usize, visible: usize) -> Vec<String> {
    let end = (start + visible).min(LIST_ROWS);
    (start..end)
        .map(|index| format!("row {index:05}  — virtualized command result"))
        .collect()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UiModel {
    pub active_tab: usize,
    pub focused_control: String,
    pub command_text: String,
    pub dropdown_open: bool,
    pub hovered: bool,
    pub animation_phase: u32,
    pub list_start: usize,
    pub terminal: TerminalGrid,
}

impl Default for UiModel {
    fn default() -> Self {
        Self {
            active_tab: 0,
            focused_control: "terminal".to_owned(),
            command_text: "Open command palette…".to_owned(),
            dropdown_open: false,
            hovered: false,
            animation_phase: 0,
            list_start: 0,
            terminal: TerminalGrid::deterministic(),
        }
    }
}

impl UiModel {
    pub fn advance_animation(&mut self) {
        self.animation_phase = self.animation_phase.wrapping_add(1);
    }

    pub fn choose_tab(&mut self, index: usize) {
        self.active_tab = index.min(9);
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DaemonSmoke {
    pub session_id: SessionId,
    pub snapshot_revision: u64,
    pub current_revision: u64,
    pub delta_count: usize,
    pub snapshot_cells: usize,
}

#[derive(Debug)]
pub enum SmokeError {
    Client(ClientError),
    NoSessions,
    InvalidSession(String),
}

impl Display for SmokeError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Client(error) => write!(formatter, "IPC: {error}"),
            Self::NoSessions => formatter.write_str("daemon has no sessions"),
            Self::InvalidSession(value) => write!(formatter, "invalid session id {value}"),
        }
    }
}

impl std::error::Error for SmokeError {}

impl From<ClientError> for SmokeError {
    fn from(error: ClientError) -> Self {
        Self::Client(error)
    }
}

pub fn daemon_smoke(
    socket: &Path,
    requested_session: Option<&str>,
) -> Result<DaemonSmoke, SmokeError> {
    let mut client = Client::connect(socket)?;
    let sessions: ListSessionsResponse = client.request(
        MessageKind::ListSessionsRequest,
        MessageKind::ListSessionsResponse,
        &ListSessionsRequest,
    )?;
    let session_id = if let Some(value) = requested_session {
        value
            .parse()
            .map_err(|_| SmokeError::InvalidSession(value.to_owned()))?
    } else {
        sessions
            .sessions
            .first()
            .map(|session| session.session_id)
            .ok_or(SmokeError::NoSessions)?
    };
    let attached: AttachSessionResponse = client.request(
        MessageKind::AttachSessionRequest,
        MessageKind::AttachSessionResponse,
        &AttachSessionRequest { session_id },
    )?;
    let snapshot: SnapshotResponse = client.request(
        MessageKind::SnapshotRequest,
        MessageKind::SnapshotResponse,
        &SnapshotRequest {
            session_id,
            attachment_id: attached.attachment_id,
        },
    )?;
    let deltas: DeltaSyncResponse = client.request(
        MessageKind::RequestDeltasRequest,
        MessageKind::RequestDeltasResponse,
        &RequestDeltasRequest {
            session_id,
            attachment_id: attached.attachment_id,
            from_revision: snapshot.snapshot.revision,
        },
    )?;
    let (delta_count, current_revision) = match deltas {
        DeltaSyncResponse::Deltas {
            deltas,
            current_revision,
        } => (deltas.len(), current_revision.0),
        DeltaSyncResponse::SnapshotRequired { current_revision } => (0, current_revision.0),
    };
    let _: Result<DetachSessionResponse, _> = client.request(
        MessageKind::DetachSessionRequest,
        MessageKind::DetachSessionResponse,
        &DetachSessionRequest {
            session_id,
            attachment_id: attached.attachment_id,
        },
    );
    Ok(DaemonSmoke {
        session_id,
        snapshot_revision: snapshot.snapshot.revision.0,
        current_revision,
        delta_count,
        snapshot_cells: snapshot.snapshot.rows.iter().map(Vec::len).sum(),
    })
}

#[must_use]
pub fn snapshot_summary(snapshot: &FullSnapshot) -> String {
    format!(
        "snapshot revision={} size={}x{} cells={}",
        snapshot.revision.0,
        snapshot.size.columns,
        snapshot.size.rows,
        snapshot.rows.iter().map(Vec::len).sum::<usize>()
    )
}

const fn is_combining(character: char) -> bool {
    matches!(
        character,
        '\u{0300}'..='\u{036f}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}'
    )
}

const fn is_wide(character: char) -> bool {
    matches!(
        character,
        '\u{1100}'..='\u{115f}'
            | '\u{2329}'..='\u{232a}'
            | '\u{2e80}'..='\u{a4cf}'
            | '\u{ac00}'..='\u{d7a3}'
            | '\u{f900}'..='\u{faff}'
            | '\u{fe10}'..='\u{fe19}'
            | '\u{fe30}'..='\u{fe6f}'
            | '\u{ff00}'..='\u{ff60}'
            | '\u{ffe0}'..='\u{ffe6}'
            | '\u{1f300}'..='\u{1faff}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_grid_has_exact_viewport_dimensions() {
        let grid = TerminalGrid::deterministic();
        assert_eq!(grid.cells.len(), TERMINAL_COLUMNS * TERMINAL_ROWS);
        assert_eq!(grid.cell(1, 8).base, '界');
        assert_eq!(grid.cell(1, 9).width, 0);
        assert!(grid.cells.iter().any(|cell| cell.combining == "\u{301}"));
        assert!(grid.cells.iter().any(|cell| cell.base == '🦀'));
    }

    #[test]
    fn geometry_is_gap_free_at_required_scale_factors() {
        for scale in UI_SCALE_FACTORS {
            validate_geometry(scale).unwrap();
        }
    }

    #[test]
    fn localized_workload_is_smaller_than_viewport() {
        let grid = TerminalGrid::deterministic();
        let plan = build_render_plan(&grid, Workload::SingleCell, false, 1, 0);
        assert_eq!(plan.painted_cells, 1);
        assert!(plan.painted_cells < TERMINAL_COLUMNS * TERMINAL_ROWS);
    }

    #[test]
    fn hidden_terminal_models_do_no_render_work() {
        let grid = TerminalGrid::deterministic();
        let plan = build_render_plan(&grid, Workload::Flood, false, 1, 10);
        assert_eq!(plan.painted_cells, 0);
        assert_eq!(plan.background_runs, 0);
    }

    #[test]
    fn virtual_list_is_bounded_to_visible_rows() {
        let rows = virtual_rows(120, 28);
        assert_eq!(rows.len(), 28);
        assert_eq!(
            rows.first().unwrap(),
            "row 00120  — virtualized command result"
        );
        assert!(rows.len() < LIST_ROWS);
    }

    #[test]
    fn raster_dimensions_are_scale_aware() {
        assert_eq!(raster_dimensions(1.0), (1280, 800));
        assert_eq!(raster_dimensions(1.25), (1600, 1000));
    }

    #[test]
    fn style_and_cursor_corpus_is_present() {
        let grid = TerminalGrid::deterministic();
        assert!(grid.cells.iter().any(|cell| cell.attrs.bold));
        assert!(grid.cells.iter().any(|cell| cell.attrs.italic));
        assert!(grid.cells.iter().any(|cell| cell.attrs.underline));
        assert!(grid.cells.iter().any(|cell| cell.attrs.inverse));
        assert!(grid.cells.iter().any(|cell| cell.attrs.strikethrough));
        let plan = build_render_plan(&grid, Workload::Scroll, false, 1, 0);
        assert_eq!(plan.selection_count, 1);
        assert_eq!(plan.cursor_count, 1);
    }
}
