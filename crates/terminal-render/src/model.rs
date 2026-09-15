use std::collections::BTreeSet;
use std::fmt;

use terminal_core::{
    CellWire, CursorWire, FullSnapshot, GridSize, RenderDelta, Revision, RowDelta, SessionId,
};

// These values are the stable wire projection of alacritty_terminal 0.26's
// cell::Flags. The UI intentionally depends on the project-owned wire contract,
// not on Alacritty types.
pub const ATTR_INVERSE: u16 = 1 << 0;
pub const ATTR_BOLD: u16 = 1 << 1;
pub const ATTR_ITALIC: u16 = 1 << 2;
pub const ATTR_UNDERLINE: u16 = 1 << 3;
pub const ATTR_DIM: u16 = 1 << 7;
pub const ATTR_HIDDEN: u16 = 1 << 8;
pub const ATTR_STRIKEOUT: u16 = 1 << 9;
pub const ATTR_DOUBLE_UNDERLINE: u16 = 1 << 11;
pub const ATTR_UNDERCURL: u16 = 1 << 12;
pub const ATTR_DOTTED_UNDERLINE: u16 = 1 << 13;
pub const ATTR_DASHED_UNDERLINE: u16 = 1 << 14;

const MAX_GRID_CELLS: usize = 4_000_000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirtyRegion {
    pub row: u16,
    pub start_column: u16,
    pub end_column: u16,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeltaApplyReport {
    pub rows_changed: usize,
    pub cells_changed: usize,
    pub dirty_regions: Vec<DirtyRegion>,
    pub cursor_changed: bool,
    pub title_changed: bool,
    pub display_offset_changed: bool,
    pub size_changed: bool,
    pub old_revision: Revision,
    pub new_revision: Revision,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ModelError {
    InvalidSize(GridSize),
    GridTooLarge {
        columns: u16,
        rows: u16,
    },
    SnapshotRowCount {
        expected: usize,
        actual: usize,
    },
    SnapshotColumnCount {
        row: usize,
        expected: usize,
        actual: usize,
    },
    InvalidCellWidth {
        row: usize,
        column: usize,
        width: u8,
    },
    BrokenWideCell {
        row: usize,
        column: usize,
    },
    OrphanWideContinuation {
        row: usize,
        column: usize,
    },
    InvalidCursorShape {
        shape: u8,
    },
    CursorOutOfBounds {
        row: u16,
        column: u16,
    },
    SessionMismatch {
        expected: SessionId,
        actual: SessionId,
    },
    RevisionMismatch {
        expected: Revision,
        actual: Revision,
    },
    RevisionNotSequential {
        base: Revision,
        new: Revision,
    },
    DeltaRowOutOfBounds {
        row: u16,
    },
    DeltaRangeOutOfBounds {
        row: u16,
        start: u16,
        len: usize,
    },
    ResizeDeltaNotFull,
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSize(size) => write!(f, "invalid terminal size {size:?}"),
            Self::GridTooLarge { columns, rows } => {
                write!(f, "terminal grid {columns}x{rows} exceeds client limit")
            }
            Self::SnapshotRowCount { expected, actual } => {
                write!(f, "snapshot has {actual} rows; expected {expected}")
            }
            Self::SnapshotColumnCount {
                row,
                expected,
                actual,
            } => {
                write!(
                    f,
                    "snapshot row {row} has {actual} cells; expected {expected}"
                )
            }
            Self::InvalidCellWidth { row, column, width } => {
                write!(
                    f,
                    "snapshot cell ({column},{row}) has invalid width {width}"
                )
            }
            Self::BrokenWideCell { row, column } => {
                write!(f, "wide cell ({column},{row}) lacks a continuation cell")
            }
            Self::OrphanWideContinuation { row, column } => write!(
                f,
                "wide-cell continuation ({column},{row}) lacks a wide leading cell"
            ),
            Self::InvalidCursorShape { shape } => {
                write!(f, "cursor has unsupported shape code {shape}")
            }
            Self::CursorOutOfBounds { row, column } => {
                write!(f, "cursor ({column},{row}) is outside the grid")
            }
            Self::SessionMismatch { expected, actual } => {
                write!(f, "delta session {actual} does not match {expected}")
            }
            Self::RevisionMismatch { expected, actual } => {
                write!(
                    f,
                    "delta base revision {actual:?} does not match local {expected:?}"
                )
            }
            Self::RevisionNotSequential { base, new } => {
                write!(f, "delta revision {base:?}->{new:?} is not sequential")
            }
            Self::DeltaRowOutOfBounds { row } => write!(f, "delta row {row} is outside the grid"),
            Self::DeltaRangeOutOfBounds { row, start, len } => {
                write!(
                    f,
                    "delta row {row} range starts at {start} and contains {len} cells"
                )
            }
            Self::ResizeDeltaNotFull => f.write_str("a resize delta must contain the full grid"),
        }
    }
}

impl std::error::Error for ModelError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeltaApplyError {
    Model(ModelError),
    RevisionMismatch { local: Revision, base: Revision },
}

impl fmt::Display for DeltaApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Model(error) => error.fmt(f),
            Self::RevisionMismatch { local, base } => {
                write!(
                    f,
                    "delta chain mismatch: local {local:?}, delta base {base:?}"
                )
            }
        }
    }
}

impl std::error::Error for DeltaApplyError {}

/// The client-side authoritative render state. It has no parser, PTY, or
/// terminal-mode knowledge; those remain daemon responsibilities.
#[derive(Clone, Debug)]
pub struct TerminalModel {
    session_id: SessionId,
    revision: Revision,
    size: GridSize,
    title: String,
    display_offset: u32,
    cursor: CursorWire,
    rows: Vec<Vec<CellWire>>,
    dirty_rows: BTreeSet<u16>,
    dirty_regions: Vec<DirtyRegion>,
    all_rows_dirty: bool,
}

impl TerminalModel {
    pub fn from_snapshot(snapshot: FullSnapshot) -> Result<Self, ModelError> {
        validate_snapshot(&snapshot)?;
        let rows = snapshot.rows;
        let dirty_rows = (0..snapshot.size.rows).collect();
        let dirty_regions = (0..snapshot.size.rows)
            .map(|row| DirtyRegion {
                row,
                start_column: 0,
                end_column: snapshot.size.columns.saturating_sub(1),
            })
            .collect();
        Ok(Self {
            session_id: snapshot.session_id,
            revision: snapshot.revision,
            size: snapshot.size,
            title: snapshot.title,
            display_offset: snapshot.display_offset,
            cursor: snapshot.cursor,
            rows,
            dirty_rows,
            dirty_regions,
            all_rows_dirty: true,
        })
    }

    /// Validate first, then replace the entire state in one assignment. A
    /// malformed snapshot therefore cannot leave a half-updated terminal.
    pub fn replace_snapshot(&mut self, snapshot: FullSnapshot) -> Result<(), ModelError> {
        if snapshot.session_id != self.session_id {
            return Err(ModelError::SessionMismatch {
                expected: self.session_id,
                actual: snapshot.session_id,
            });
        }
        validate_snapshot(&snapshot)?;
        let replacement = Self::from_snapshot(snapshot)?;
        *self = replacement;
        Ok(())
    }

    pub fn apply_delta(&mut self, delta: RenderDelta) -> Result<DeltaApplyReport, DeltaApplyError> {
        if delta.session_id != self.session_id {
            return Err(DeltaApplyError::Model(ModelError::SessionMismatch {
                expected: self.session_id,
                actual: delta.session_id,
            }));
        }
        if delta.base_revision != self.revision {
            return Err(DeltaApplyError::RevisionMismatch {
                local: self.revision,
                base: delta.base_revision,
            });
        }
        if delta.new_revision.0 != delta.base_revision.0.saturating_add(1) {
            return Err(DeltaApplyError::Model(ModelError::RevisionNotSequential {
                base: delta.base_revision,
                new: delta.new_revision,
            }));
        }

        let size = delta.size.unwrap_or(self.size);
        if size != self.size && !size.is_valid() {
            return Err(DeltaApplyError::Model(ModelError::InvalidSize(size)));
        }
        validate_grid_size(size).map_err(DeltaApplyError::Model)?;
        let cursor = delta.cursor.as_ref().unwrap_or(&self.cursor);
        validate_cursor(cursor, size).map_err(DeltaApplyError::Model)?;

        let mut rows = if size == self.size {
            self.rows.clone()
        } else {
            if delta.rows.len() != usize::from(size.rows)
                || delta.rows.iter().any(|row| {
                    row.start_column != 0 || row.cells.len() != usize::from(size.columns)
                })
            {
                return Err(DeltaApplyError::Model(ModelError::ResizeDeltaNotFull));
            }
            vec![Vec::new(); usize::from(size.rows)]
        };

        for row_delta in &delta.rows {
            validate_row_delta(row_delta, size).map_err(DeltaApplyError::Model)?;
            let row = &mut rows[usize::from(row_delta.row)];
            if row.is_empty() {
                row.resize_with(usize::from(size.columns), blank_cell);
            }
            let start = usize::from(row_delta.start_column);
            for (offset, cell) in row_delta.cells.iter().enumerate() {
                row[start + offset] = cell.clone();
            }
        }

        if size != self.size {
            for (row_index, row) in rows.iter().enumerate() {
                if row.len() != usize::from(size.columns) {
                    return Err(DeltaApplyError::Model(ModelError::SnapshotColumnCount {
                        row: row_index,
                        expected: usize::from(size.columns),
                        actual: row.len(),
                    }));
                }
            }
        }
        validate_rows(&rows, size).map_err(DeltaApplyError::Model)?;

        let mut dirty_rows = Vec::new();
        let mut dirty_regions = Vec::new();
        let mut cells_changed = 0;
        for row_delta in &delta.rows {
            let row_index = usize::from(row_delta.row);
            let changed = if size != self.size {
                row_delta.cells.len()
            } else {
                row_delta
                    .cells
                    .iter()
                    .enumerate()
                    .filter(|(offset, cell)| {
                        self.rows[row_index][usize::from(row_delta.start_column) + *offset]
                            != **cell
                    })
                    .count()
            };
            if changed > 0 {
                dirty_rows.push(row_delta.row);
                dirty_regions.push(DirtyRegion {
                    row: row_delta.row,
                    start_column: row_delta.start_column,
                    end_column: row_delta
                        .start_column
                        .saturating_add(row_delta.cells.len().saturating_sub(1) as u16),
                });
                cells_changed += changed;
            }
        }
        dirty_rows.sort_unstable();
        dirty_rows.dedup();

        let old_revision = self.revision;
        let cursor_changed = delta
            .cursor
            .as_ref()
            .is_some_and(|cursor| *cursor != self.cursor);
        let title_changed = delta
            .title
            .as_ref()
            .is_some_and(|title| title != &self.title);
        let display_offset_changed = delta
            .display_offset
            .is_some_and(|offset| offset != self.display_offset);
        let size_changed = size != self.size;
        self.size = size;
        self.rows = rows;
        self.title = delta.title.unwrap_or_else(|| self.title.clone());
        self.display_offset = delta.display_offset.unwrap_or(self.display_offset);
        self.cursor = delta.cursor.unwrap_or_else(|| self.cursor.clone());
        self.revision = delta.new_revision;
        if size_changed {
            self.all_rows_dirty = true;
        }
        if size_changed {
            self.dirty_rows = (0..size.rows).collect();
            self.dirty_regions = (0..size.rows)
                .map(|row| DirtyRegion {
                    row,
                    start_column: 0,
                    end_column: size.columns.saturating_sub(1),
                })
                .collect();
        } else {
            self.dirty_rows.extend(dirty_rows.iter().copied());
            self.dirty_regions.extend(dirty_regions.iter().cloned());
        }

        let report_dirty_regions = if size_changed {
            (0..size.rows)
                .map(|row| DirtyRegion {
                    row,
                    start_column: 0,
                    end_column: size.columns.saturating_sub(1),
                })
                .collect()
        } else {
            dirty_regions
        };

        Ok(DeltaApplyReport {
            rows_changed: if size_changed {
                usize::from(size.rows)
            } else {
                dirty_rows.len()
            },
            cells_changed,
            dirty_regions: report_dirty_regions,
            cursor_changed,
            title_changed,
            display_offset_changed,
            size_changed,
            old_revision,
            new_revision: self.revision,
        })
    }

    #[must_use]
    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    #[must_use]
    pub fn revision(&self) -> Revision {
        self.revision
    }

    #[must_use]
    pub fn size(&self) -> GridSize {
        self.size
    }

    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    #[must_use]
    pub fn display_offset(&self) -> u32 {
        self.display_offset
    }

    #[must_use]
    pub fn cursor(&self) -> &CursorWire {
        &self.cursor
    }

    #[must_use]
    pub fn rows(&self) -> &[Vec<CellWire>] {
        &self.rows
    }

    #[must_use]
    pub fn row(&self, row: u16) -> Option<&[CellWire]> {
        self.rows.get(usize::from(row)).map(Vec::as_slice)
    }

    pub fn dirty_rows(&self) -> impl Iterator<Item = u16> + '_ {
        self.dirty_rows.iter().copied()
    }

    #[must_use]
    pub fn dirty_regions(&self) -> &[DirtyRegion] {
        &self.dirty_regions
    }

    #[must_use]
    pub fn all_rows_dirty(&self) -> bool {
        self.all_rows_dirty
    }

    pub fn clear_dirty(&mut self) {
        self.dirty_rows.clear();
        self.dirty_regions.clear();
        self.all_rows_dirty = false;
    }
}

fn validate_snapshot(snapshot: &FullSnapshot) -> Result<(), ModelError> {
    validate_grid_size(snapshot.size)?;
    if snapshot.rows.len() != usize::from(snapshot.size.rows) {
        return Err(ModelError::SnapshotRowCount {
            expected: usize::from(snapshot.size.rows),
            actual: snapshot.rows.len(),
        });
    }
    validate_cursor(&snapshot.cursor, snapshot.size)?;
    validate_rows(&snapshot.rows, snapshot.size)
}

fn validate_grid_size(size: GridSize) -> Result<(), ModelError> {
    if !size.is_valid() {
        return Err(ModelError::InvalidSize(size));
    }
    if usize::from(size.columns) * usize::from(size.rows) > MAX_GRID_CELLS {
        return Err(ModelError::GridTooLarge {
            columns: size.columns,
            rows: size.rows,
        });
    }
    Ok(())
}

fn validate_cursor(cursor: &CursorWire, size: GridSize) -> Result<(), ModelError> {
    if cursor.shape > 4 {
        return Err(ModelError::InvalidCursorShape {
            shape: cursor.shape,
        });
    }
    if cursor.row >= size.rows || cursor.column >= size.columns {
        return Err(ModelError::CursorOutOfBounds {
            row: cursor.row,
            column: cursor.column,
        });
    }
    Ok(())
}

fn validate_rows(rows: &[Vec<CellWire>], size: GridSize) -> Result<(), ModelError> {
    for (row_index, row) in rows.iter().enumerate() {
        if row.len() != usize::from(size.columns) {
            return Err(ModelError::SnapshotColumnCount {
                row: row_index,
                expected: usize::from(size.columns),
                actual: row.len(),
            });
        }
        for (column, cell) in row.iter().enumerate() {
            validate_cell(cell, row_index, column)?;
            if cell.width == 2 && (column + 1 >= row.len() || row[column + 1].width != 0) {
                return Err(ModelError::BrokenWideCell {
                    row: row_index,
                    column,
                });
            }
            // Alacritty can use a trailing width-0 sentinel for a wide glyph
            // that reflowed across a wrapped row. Every other continuation
            // must be immediately preceded by a width-2 leading cell. This
            // catches a partial delta that updates only the old wide lead and
            // would otherwise leave stale continuation state behind.
            if cell.width == 0
                && column + 1 < row.len()
                && (column == 0 || row[column - 1].width != 2)
            {
                return Err(ModelError::OrphanWideContinuation {
                    row: row_index,
                    column,
                });
            }
        }
    }
    Ok(())
}

fn validate_cell(cell: &CellWire, row: usize, column: usize) -> Result<(), ModelError> {
    if !matches!(cell.width, 0..=2) {
        return Err(ModelError::InvalidCellWidth {
            row,
            column,
            width: cell.width,
        });
    }
    Ok(())
}

fn validate_row_delta(row: &RowDelta, size: GridSize) -> Result<(), ModelError> {
    if row.row >= size.rows {
        return Err(ModelError::DeltaRowOutOfBounds { row: row.row });
    }
    let end = usize::from(row.start_column) + row.cells.len();
    if row.start_column >= size.columns || end > usize::from(size.columns) {
        return Err(ModelError::DeltaRangeOutOfBounds {
            row: row.row,
            start: row.start_column,
            len: row.cells.len(),
        });
    }
    for (offset, cell) in row.cells.iter().enumerate() {
        validate_cell(
            cell,
            usize::from(row.row),
            usize::from(row.start_column) + offset,
        )?;
    }
    Ok(())
}

fn blank_cell() -> CellWire {
    CellWire {
        base: ' ',
        zero_width: Vec::new(),
        fg: terminal_core::ColorWire::Default,
        bg: terminal_core::ColorWire::Default,
        underline_color: None,
        attrs: 0,
        width: 1,
        hyperlink: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_core::{ColorWire, RowDelta};

    fn cell(base: char) -> CellWire {
        CellWire {
            base,
            zero_width: Vec::new(),
            fg: ColorWire::Default,
            bg: ColorWire::Default,
            underline_color: None,
            attrs: 0,
            width: 1,
            hyperlink: None,
        }
    }

    fn snapshot() -> FullSnapshot {
        let size = GridSize::new(4, 2);
        FullSnapshot {
            session_id: SessionId([7; 16]),
            revision: Revision(1),
            size,
            title: "termstead".to_owned(),
            display_offset: 0,
            cursor: CursorWire {
                row: 0,
                column: 0,
                shape: 0,
                visible: true,
                blinking: true,
            },
            rows: vec![vec![cell('a'), cell('b'), cell('c'), cell('d')]; 2],
        }
    }

    #[test]
    fn localized_delta_updates_only_one_row_and_revision() {
        let mut model = TerminalModel::from_snapshot(snapshot()).unwrap();
        model.clear_dirty();
        let report = model
            .apply_delta(RenderDelta {
                session_id: SessionId([7; 16]),
                base_revision: Revision(1),
                new_revision: Revision(2),
                size: None,
                title: None,
                display_offset: None,
                cursor: None,
                rows: vec![RowDelta {
                    row: 1,
                    start_column: 2,
                    cells: vec![cell('Z')],
                }],
            })
            .unwrap();
        assert_eq!(report.rows_changed, 1);
        assert_eq!(report.cells_changed, 1);
        assert_eq!(model.row(0).unwrap()[2].base, 'c');
        assert_eq!(model.row(1).unwrap()[2].base, 'Z');
        assert_eq!(model.dirty_rows().collect::<Vec<_>>(), vec![1]);
        assert_eq!(model.revision(), Revision(2));
    }

    #[test]
    fn cursor_only_delta_does_not_dirty_text_rows() {
        let mut model = TerminalModel::from_snapshot(snapshot()).unwrap();
        model.clear_dirty();
        let report = model
            .apply_delta(RenderDelta {
                session_id: SessionId([7; 16]),
                base_revision: Revision(1),
                new_revision: Revision(2),
                size: None,
                title: None,
                display_offset: None,
                cursor: Some(CursorWire {
                    row: 1,
                    column: 3,
                    shape: 2,
                    visible: true,
                    blinking: false,
                }),
                rows: Vec::new(),
            })
            .unwrap();
        assert!(report.cursor_changed);
        assert_eq!(model.dirty_rows().count(), 0);
    }

    #[test]
    fn wide_and_combining_cells_are_preserved() {
        let mut snapshot = snapshot();
        snapshot.rows[0][1] = CellWire {
            base: '界',
            zero_width: vec!['́'],
            fg: ColorWire::Default,
            bg: ColorWire::Default,
            underline_color: None,
            attrs: 0,
            width: 2,
            hyperlink: None,
        };
        snapshot.rows[0][2] = CellWire {
            base: ' ',
            zero_width: Vec::new(),
            fg: ColorWire::Default,
            bg: ColorWire::Default,
            underline_color: None,
            attrs: 0,
            width: 0,
            hyperlink: None,
        };
        let model = TerminalModel::from_snapshot(snapshot).unwrap();
        assert_eq!(model.row(0).unwrap()[1].width, 2);
        assert_eq!(model.row(0).unwrap()[1].zero_width, vec!['́']);
        assert_eq!(model.row(0).unwrap()[2].width, 0);
    }

    #[test]
    fn revision_mismatch_is_non_mutating() {
        let mut model = TerminalModel::from_snapshot(snapshot()).unwrap();
        model.clear_dirty();
        let before = model.clone();
        let error = model
            .apply_delta(RenderDelta {
                session_id: SessionId([7; 16]),
                base_revision: Revision(99),
                new_revision: Revision(100),
                size: None,
                title: Some("bad".to_owned()),
                display_offset: None,
                cursor: None,
                rows: Vec::new(),
            })
            .unwrap_err();
        assert!(matches!(error, DeltaApplyError::RevisionMismatch { .. }));
        assert_eq!(model.revision(), before.revision());
        assert_eq!(model.title(), before.title());
    }

    #[test]
    fn resize_delta_marks_the_entire_new_grid_dirty() {
        let mut model = TerminalModel::from_snapshot(snapshot()).unwrap();
        model.clear_dirty();
        let size = GridSize::new(6, 3);
        let report = model
            .apply_delta(RenderDelta {
                session_id: SessionId([7; 16]),
                base_revision: Revision(1),
                new_revision: Revision(2),
                size: Some(size),
                title: None,
                display_offset: None,
                cursor: None,
                rows: (0..size.rows)
                    .map(|row| RowDelta {
                        row,
                        start_column: 0,
                        cells: vec![cell(' '); usize::from(size.columns)],
                    })
                    .collect(),
            })
            .unwrap();
        assert!(report.size_changed);
        assert_eq!(report.rows_changed, 3);
        assert_eq!(report.dirty_regions.len(), 3);
        assert!(
            report
                .dirty_regions
                .iter()
                .all(|region| region.start_column == 0 && region.end_column == 5)
        );
        assert_eq!(model.dirty_rows().collect::<Vec<_>>(), vec![0, 1, 2]);
        assert!(model.all_rows_dirty());
    }

    #[test]
    fn malformed_snapshot_is_rejected_before_model_creation() {
        let mut value = snapshot();
        value.rows[0][0].width = 3;
        assert!(matches!(
            TerminalModel::from_snapshot(value),
            Err(ModelError::InvalidCellWidth { .. })
        ));
    }

    #[test]
    fn partial_wide_lead_replacement_rejects_stale_continuation() {
        let mut snapshot = snapshot();
        snapshot.rows[0][1] = CellWire {
            base: '界',
            zero_width: Vec::new(),
            fg: ColorWire::Default,
            bg: ColorWire::Default,
            underline_color: None,
            attrs: 0,
            width: 2,
            hyperlink: None,
        };
        snapshot.rows[0][2] = CellWire {
            base: ' ',
            zero_width: Vec::new(),
            fg: ColorWire::Default,
            bg: ColorWire::Default,
            underline_color: None,
            attrs: 0,
            width: 0,
            hyperlink: None,
        };
        let mut model = TerminalModel::from_snapshot(snapshot).unwrap();
        model.clear_dirty();
        let before = model.clone();

        let error = model
            .apply_delta(RenderDelta {
                session_id: SessionId([7; 16]),
                base_revision: Revision(1),
                new_revision: Revision(2),
                size: None,
                title: None,
                display_offset: None,
                cursor: None,
                rows: vec![RowDelta {
                    row: 0,
                    start_column: 1,
                    cells: vec![cell('Z')],
                }],
            })
            .unwrap_err();

        assert!(matches!(
            error,
            DeltaApplyError::Model(ModelError::OrphanWideContinuation { row: 0, column: 2 })
        ));
        assert_eq!(model.rows(), before.rows());
        assert_eq!(model.revision(), before.revision());
    }

    #[test]
    fn resize_without_cursor_rejects_an_out_of_bounds_existing_cursor() {
        let mut snapshot = snapshot();
        snapshot.cursor = CursorWire {
            row: 1,
            column: 3,
            ..snapshot.cursor
        };
        let mut model = TerminalModel::from_snapshot(snapshot).unwrap();
        model.clear_dirty();
        let before = model.clone();
        let size = GridSize::new(2, 1);

        let error = model
            .apply_delta(RenderDelta {
                session_id: SessionId([7; 16]),
                base_revision: Revision(1),
                new_revision: Revision(2),
                size: Some(size),
                title: None,
                display_offset: None,
                cursor: None,
                rows: vec![RowDelta {
                    row: 0,
                    start_column: 0,
                    cells: vec![cell('x'); usize::from(size.columns)],
                }],
            })
            .unwrap_err();

        assert!(matches!(
            error,
            DeltaApplyError::Model(ModelError::CursorOutOfBounds { .. })
        ));
        assert_eq!(model.size(), before.size());
        assert_eq!(model.cursor(), before.cursor());
        assert_eq!(model.revision(), before.revision());
    }

    #[test]
    fn unsupported_cursor_shape_is_rejected_without_model_mutation() {
        let mut model = TerminalModel::from_snapshot(snapshot()).unwrap();
        model.clear_dirty();
        let before = model.clone();
        let error = model
            .apply_delta(RenderDelta {
                session_id: SessionId([7; 16]),
                base_revision: Revision(1),
                new_revision: Revision(2),
                size: None,
                title: None,
                display_offset: None,
                cursor: Some(CursorWire {
                    shape: 5,
                    ..before.cursor.clone()
                }),
                rows: Vec::new(),
            })
            .unwrap_err();

        assert!(matches!(
            error,
            DeltaApplyError::Model(ModelError::InvalidCursorShape { shape: 5 })
        ));
        assert_eq!(model.cursor(), before.cursor());
        assert_eq!(model.revision(), before.revision());
    }
}
