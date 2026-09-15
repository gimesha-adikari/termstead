use terminal_core::GridSize;

/// A point in the logical GPUI coordinate space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PixelPoint {
    pub x: f32,
    pub y: f32,
}

/// A cell coordinate in a terminal grid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CellPosition {
    pub column: u16,
    pub row: u16,
}

/// A cell rectangle in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// The fixed-pitch geometry used by the terminal renderer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridGeometry {
    pub columns: u16,
    pub rows: u16,
    pub cell_width: f32,
    pub cell_height: f32,
}

impl GridGeometry {
    #[must_use]
    pub const fn new(size: GridSize, cell_width: f32, cell_height: f32) -> Self {
        Self {
            columns: size.columns,
            rows: size.rows,
            cell_width,
            cell_height,
        }
    }

    #[must_use]
    pub fn cell_rect(self, column: u16, row: u16) -> Option<CellRect> {
        if column >= self.columns || row >= self.rows {
            return None;
        }
        Some(CellRect {
            x: f32::from(column) * self.cell_width,
            y: f32::from(row) * self.cell_height,
            width: self.cell_width,
            height: self.cell_height,
        })
    }

    /// Convert a point relative to the terminal surface to a cell.
    /// Points on the right/bottom edge are outside the grid, not clamped into it.
    #[must_use]
    pub fn cell_for_point(self, point: PixelPoint) -> Option<CellPosition> {
        if self.cell_width <= 0.0 || self.cell_height <= 0.0 || point.x < 0.0 || point.y < 0.0 {
            return None;
        }
        let column = (point.x / self.cell_width).floor();
        let row = (point.y / self.cell_height).floor();
        if !column.is_finite() || !row.is_finite() {
            return None;
        }
        let column = column as u16;
        let row = row as u16;
        (column < self.columns && row < self.rows).then_some(CellPosition { column, row })
    }

    #[must_use]
    pub fn content_width(self) -> f32 {
        f32::from(self.columns) * self.cell_width
    }

    #[must_use]
    pub fn content_height(self) -> f32 {
        f32::from(self.rows) * self.cell_height
    }
}

/// Round both ends of a scaled cell edge independently. This avoids cumulative
/// rounding gaps at fractional display scales.
#[must_use]
pub fn scaled_cell_edges(index: u16, cell_size: f32, scale: f32) -> (u32, u32) {
    let start = (f32::from(index) * cell_size * scale).round().max(0.0) as u32;
    let end = (f32::from(index.saturating_add(1)) * cell_size * scale)
        .round()
        .max(start as f32) as u32;
    (start, end)
}

#[must_use]
pub fn grid_size_for_viewport(
    width: f32,
    height: f32,
    cell_width: f32,
    cell_height: f32,
    scale: f32,
) -> GridSize {
    let columns = (width / cell_width).floor().clamp(2.0, f32::from(u16::MAX)) as u16;
    let rows = (height / cell_height)
        .floor()
        .clamp(1.0, f32::from(u16::MAX)) as u16;
    GridSize {
        columns,
        rows,
        cell_width_px: scaled_physical(cell_width, scale),
        cell_height_px: scaled_physical(cell_height, scale),
    }
}

fn scaled_physical(value: f32, scale: f32) -> u16 {
    (value * scale).round().clamp(1.0, f32::from(u16::MAX)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_maps_only_points_inside_the_grid() {
        let geometry = GridGeometry::new(GridSize::new(80, 24), 8.0, 16.0);
        assert_eq!(
            geometry.cell_for_point(PixelPoint { x: 8.1, y: 31.9 }),
            Some(CellPosition { column: 1, row: 1 })
        );
        assert_eq!(
            geometry.cell_for_point(PixelPoint { x: -0.1, y: 0.0 }),
            None
        );
        assert_eq!(
            geometry.cell_for_point(PixelPoint { x: 640.0, y: 0.0 }),
            None
        );
    }

    #[test]
    fn fractional_scale_edges_are_contiguous() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let mut previous = 0;
            for column in 0..80 {
                let (start, end) = scaled_cell_edges(column, 8.0, scale);
                assert_eq!(start, previous, "gap at scale {scale} column {column}");
                assert!(end >= start);
                previous = end;
            }
        }
    }

    #[test]
    fn viewport_resize_uses_physical_cell_metrics() {
        let size = grid_size_for_viewport(960.0, 480.0, 8.0, 16.0, 1.25);
        assert_eq!(size.columns, 120);
        assert_eq!(size.rows, 30);
        assert_eq!(size.cell_width_px, 10);
        assert_eq!(size.cell_height_px, 20);
    }
}
