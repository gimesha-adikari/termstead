#![forbid(unsafe_code)]

mod geometry;
mod input;
mod model;
mod renderer;

pub use geometry::{
    CellPosition, CellRect, GridGeometry, PixelPoint, grid_size_for_viewport, scaled_cell_edges,
};
pub use input::{KeyEventSample, KeyModifierSample, key_input_from_sample};
pub use model::{
    ATTR_BOLD, ATTR_DASHED_UNDERLINE, ATTR_DIM, ATTR_DOTTED_UNDERLINE, ATTR_DOUBLE_UNDERLINE,
    ATTR_HIDDEN, ATTR_INVERSE, ATTR_ITALIC, ATTR_STRIKEOUT, ATTR_UNDERCURL, ATTR_UNDERLINE,
    DeltaApplyError, DeltaApplyReport, DirtyRegion, ModelError, TerminalModel,
};
pub use renderer::{
    PaintStats, SelectionRange, TerminalRenderConfig, TerminalRenderer, TerminalTheme, cursor_rect,
};
