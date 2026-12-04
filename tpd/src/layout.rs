//! Tiling geometry: pure functions from an area and a window count to tile rectangles.

use smithay::utils::{Logical, Point, Rectangle};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// Each window takes half of the remaining space, splitting along its longer side.
    Dwindle,
    /// The first window takes `MASTER_RATIO` of the width; the rest stack in a column.
    Master,
}

const MASTER_RATIO: f64 = 0.55;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// Tiles for `count` windows in `area`, with `gap` between tiles and around the edge.
pub fn tile(layout: Layout, area: Rectangle<i32, Logical>, count: usize, gap: i32) -> Vec<Rectangle<i32, Logical>> {
    if count == 0 {
        return Vec::new();
    }
    // Inset the area by half a gap and every tile by half a gap: gap-sized space everywhere.
    let half = gap / 2;
    let inner = inset(area, half);
    let tiles = match layout {
        Layout::Dwindle => dwindle(inner, count),
        Layout::Master => master(inner, count),
    };
    tiles.into_iter().map(|tile| inset(tile, half)).collect()
}

fn inset(rect: Rectangle<i32, Logical>, by: i32) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (rect.loc.x + by, rect.loc.y + by).into(),
        ((rect.size.w - 2 * by).max(1), (rect.size.h - 2 * by).max(1)).into(),
    )
}

fn dwindle(area: Rectangle<i32, Logical>, count: usize) -> Vec<Rectangle<i32, Logical>> {
    let mut tiles = Vec::with_capacity(count);
    let mut rest = area;
    for index in 0..count {
        if index == count - 1 {
            tiles.push(rest);
            break;
        }
        let Rectangle { loc, size } = rest;
        if size.w >= size.h {
            let left = size.w / 2;
            tiles.push(Rectangle::new(loc, (left, size.h).into()));
            rest = Rectangle::new((loc.x + left, loc.y).into(), (size.w - left, size.h).into());
        } else {
            let top = size.h / 2;
            tiles.push(Rectangle::new(loc, (size.w, top).into()));
            rest = Rectangle::new((loc.x, loc.y + top).into(), (size.w, size.h - top).into());
        }
    }
    tiles
}

fn master(area: Rectangle<i32, Logical>, count: usize) -> Vec<Rectangle<i32, Logical>> {
    if count == 1 {
        return vec![area];
    }
    let Rectangle { loc, size } = area;
    let master_width = (size.w as f64 * MASTER_RATIO) as i32;
    let mut tiles = vec![Rectangle::new(loc, (master_width, size.h).into())];
    let stack = count - 1;
    let x = loc.x + master_width;
    let width = size.w - master_width;
    for index in 0..stack {
        let top = size.h * index as i32 / stack as i32;
        let bottom = size.h * (index as i32 + 1) / stack as i32;
        tiles.push(Rectangle::new((x, loc.y + top).into(), (width, bottom - top).into()));
    }
    tiles
}

/// The tile nearest to `tiles[from]` in `direction`, measured between centers.
pub fn neighbour(tiles: &[Rectangle<i32, Logical>], from: usize, direction: Direction) -> Option<usize> {
    let center = |rect: &Rectangle<i32, Logical>| -> Point<i32, Logical> {
        (rect.loc.x + rect.size.w / 2, rect.loc.y + rect.size.h / 2).into()
    };
    let origin = center(tiles.get(from)?);
    tiles
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != from)
        .filter_map(|(index, rect)| {
            let c = center(rect);
            let (dx, dy) = (c.x - origin.x, c.y - origin.y);
            let ahead = match direction {
                Direction::Left => dx < 0 && dx.abs() >= dy.abs() / 2,
                Direction::Right => dx > 0 && dx.abs() >= dy.abs() / 2,
                Direction::Up => dy < 0 && dy.abs() >= dx.abs() / 2,
                Direction::Down => dy > 0 && dy.abs() >= dx.abs() / 2,
            };
            ahead.then_some((index, dx * dx + dy * dy))
        })
        .min_by_key(|(_, distance)| *distance)
        .map(|(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    const AREA: (i32, i32, i32, i32) = (0, 0, 1280, 800);

    fn area() -> Rectangle<i32, Logical> {
        rect(AREA.0, AREA.1, AREA.2, AREA.3)
    }

    #[test]
    fn one_window_fills_the_area_minus_the_gap() {
        assert_eq!(tile(Layout::Dwindle, area(), 1, 8), vec![rect(8, 8, 1264, 784)]);
        assert_eq!(tile(Layout::Master, area(), 1, 8), vec![rect(8, 8, 1264, 784)]);
    }

    #[test]
    fn dwindle_splits_along_the_longer_side() {
        let tiles = tile(Layout::Dwindle, area(), 3, 0);
        assert_eq!(
            tiles,
            vec![rect(0, 0, 640, 800), rect(640, 0, 640, 400), rect(640, 400, 640, 400)]
        );
    }

    #[test]
    fn tiles_keep_a_full_gap_between_them() {
        let tiles = tile(Layout::Dwindle, area(), 2, 8);
        assert_eq!(tiles[0], rect(8, 8, 628, 784));
        assert_eq!(tiles[1], rect(644, 8, 628, 784));
        assert_eq!(tiles[1].loc.x - (tiles[0].loc.x + tiles[0].size.w), 8);
    }

    #[test]
    fn master_stacks_the_rest_in_one_column_without_losing_pixels() {
        let tiles = tile(Layout::Master, rect(0, 0, 1000, 799), 4, 0);
        assert_eq!(tiles[0], rect(0, 0, 550, 799));
        assert_eq!(tiles[1..].iter().map(|t| t.size.h).sum::<i32>(), 799);
        assert!(tiles[1..].iter().all(|t| t.loc.x == 550 && t.size.w == 450));
    }

    #[test]
    fn no_windows_no_tiles() {
        assert!(tile(Layout::Dwindle, area(), 0, 8).is_empty());
    }

    #[test]
    fn neighbour_follows_the_direction() {
        // Dwindle of 3: left half, top-right, bottom-right.
        let tiles = tile(Layout::Dwindle, area(), 3, 0);
        assert_eq!(neighbour(&tiles, 0, Direction::Right), Some(1));
        assert_eq!(neighbour(&tiles, 1, Direction::Down), Some(2));
        assert_eq!(neighbour(&tiles, 2, Direction::Up), Some(1));
        assert_eq!(neighbour(&tiles, 2, Direction::Left), Some(0));
        assert_eq!(neighbour(&tiles, 0, Direction::Left), None);
    }
}
