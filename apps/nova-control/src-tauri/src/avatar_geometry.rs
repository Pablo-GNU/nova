#[derive(Clone, Copy)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Default)]
pub struct Geometry {
    anchor: Option<(i64, i64)>,
    last_position: Option<(i32, i32)>,
}

impl Geometry {
    pub const fn new() -> Self {
        Self { anchor: None, last_position: None }
    }

    pub fn place(&mut self, position: (i32, i32), old_size: (u32, u32), new_size: (u32, u32), work: Rect) -> (i32, i32) {
        if self.last_position != Some(position) || self.anchor.is_none() {
            self.anchor = Some((i64::from(position.0) + i64::from(old_size.0), i64::from(position.1) + i64::from(old_size.1)));
        }
        let anchor = self.anchor.unwrap();
        fn axis(anchor: i64, size: u32, origin: i32, extent: u32) -> i32 {
            let min = i64::from(origin);
            let max = min + i64::from(extent.saturating_sub(size));
            (anchor - i64::from(size)).clamp(min, max).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
        }
        let result = (axis(anchor.0, new_size.0, work.x, work.width), axis(anchor.1, new_size.1, work.y, work.height));
        self.last_position = Some(result);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_bottom_right_and_restores_after_clamping() {
        let mut state = Geometry::default();
        let work = Rect { x: 0, y: 0, width: 1000, height: 800 };
        assert_eq!(state.place((10, 10), (100, 100), (400, 300), work), (0, 0));
        assert_eq!(state.place((0, 0), (400, 300), (100, 100), work), (10, 10));
        assert_eq!(state.place((10, 10), (100, 100), (100, 100), work), (10, 10));
    }

    #[test]
    fn drag_after_clamping_replaces_anchor_and_negative_origins_work() {
        let mut state = Geometry::default();
        let work = Rect { x: -1000, y: -800, width: 1000, height: 800 };
        assert_eq!(state.place((-990, -790), (100, 100), (400, 300), work), (-1000, -800));
        assert_eq!(state.place((-800, -600), (400, 300), (100, 100), work), (-500, -400));
        assert_eq!(state.place((-500, -400), (100, 100), (400, 300), work), (-800, -600));
    }

    #[test]
    fn oversized_window_starts_at_work_origin() {
        let mut state = Geometry::default();
        let work = Rect { x: -100, y: 20, width: 200, height: 150 };
        assert_eq!(state.place((-50, 50), (100, 100), (400, 300), work), (-100, 20));
        assert_eq!(state.place((-100, 20), (400, 300), (100, 100), work), (-50, 50));
    }
}
