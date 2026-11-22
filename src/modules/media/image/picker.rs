//! The crop picker's geometry: a rectangle nudged, grown and shrunk with
//! buttons, since Telegram has no way to drag one. It always stays inside
//! the image, and keeps its locked ratio (to a pixel) when it has one.

use serde::{Deserialize, Serialize};

use super::geometry::{Point, Ratio, Rect, Size, place};

/// The smallest side a picked crop may have.
const MIN_SIDE: u32 = 16;

/// The ratios a picker may be locked to, in the order the lock button cycles
/// through them.
pub const LOCKS: [(u32, u32); 5] = [(1, 1), (4, 5), (3, 2), (16, 9), (9, 16)];

/// A crop being picked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Picker {
    pub rect: Rect,
    /// The image's size as the crop sees it: oriented, rotated.
    pub within: Size,
    pub step: Step,
    pub lock: Option<Ratio>,
    /// The picker's message, once sent.
    pub message: Option<i32>,
}

/// How far a button moves or resizes the crop: a percentage of the image.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum Step {
    Fine,
    #[default]
    Medium,
    Coarse,
}

impl Step {
    pub fn percent(self) -> u32 {
        match self {
            Self::Fine => 1,
            Self::Medium => 5,
            Self::Coarse => 10,
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Fine => Self::Medium,
            Self::Medium => Self::Coarse,
            Self::Coarse => Self::Fine,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Picker {
    /// A picker on an image of `within`, starting from `start` (by default
    /// the middle 80% of the image), locked to `lock` if given.
    pub fn new(within: Size, start: Option<Rect>, lock: Option<Ratio>) -> Self {
        let start = start.filter(|rect| rect.fits(within)).unwrap_or_else(|| {
            let part = |length: u32| (length * 4 / 5).max(1);
            place(
                Size::new(part(within.width), part(within.height)),
                within,
                None,
            )
        });
        let mut picker = Self {
            rect: start,
            within,
            step: Step::default(),
            lock: None,
            message: None,
        };
        if lock.is_some() {
            picker.set_lock(lock);
        }
        picker
    }

    fn centre(&self) -> Point {
        Point {
            x: self.rect.left + self.rect.width / 2,
            y: self.rect.top + self.rect.height / 2,
        }
    }

    /// The step in pixels along a side of `length`, at least one.
    fn amount(&self, length: u32) -> u32 {
        (length * self.step.percent() / 100).max(1)
    }

    pub fn nudge(&mut self, direction: Direction) {
        let (dx, dy) = (
            self.amount(self.within.width),
            self.amount(self.within.height),
        );
        let max_left = self.within.width - self.rect.width;
        let max_top = self.within.height - self.rect.height;
        let rect = &mut self.rect;
        match direction {
            Direction::Left => rect.left = rect.left.saturating_sub(dx),
            Direction::Right => rect.left = (rect.left + dx).min(max_left),
            Direction::Up => rect.top = rect.top.saturating_sub(dy),
            Direction::Down => rect.top = (rect.top + dy).min(max_top),
        }
    }

    /// Makes the crop a step bigger, around its centre.
    pub fn grow(&mut self) {
        let width = self.rect.width + self.amount(self.within.width);
        let height = self.rect.height + self.amount(self.within.height);
        self.resize(width, height);
    }

    /// Makes the crop a step smaller, around its centre.
    pub fn shrink(&mut self) {
        let width = self
            .rect
            .width
            .saturating_sub(self.amount(self.within.width));
        let height = self
            .rect
            .height
            .saturating_sub(self.amount(self.within.height));
        self.resize(width, height);
    }

    /// The crop at about `width` × `height` (just the width when locked),
    /// within the image and its limits, around the same centre.
    fn resize(&mut self, width: u32, height: u32) {
        let min = |length: u32| MIN_SIDE.min(length);
        let size = match self.lock {
            Some(ratio) => {
                let largest = ratio.largest_in(self.within);
                let width = width.clamp(min(largest.width), largest.width);
                let height =
                    (u64::from(width) * u64::from(ratio.height) / u64::from(ratio.width)) as u32;
                Size::new(width, height.clamp(1, largest.height))
            }
            None => Size::new(
                width.clamp(min(self.within.width), self.within.width),
                height.clamp(min(self.within.height), self.within.height),
            ),
        };
        self.rect = place(size, self.within, Some(self.centre()));
    }

    pub fn next_step(&mut self) {
        self.step = self.step.next();
    }

    /// Locks the crop to `lock` (the largest of that ratio inside it), or
    /// frees it.
    pub fn set_lock(&mut self, lock: Option<Ratio>) {
        self.lock = lock;
        if let Some(ratio) = lock {
            let size = ratio.largest_in(self.rect.size());
            self.rect = place(size, self.within, Some(self.centre()));
        }
    }

    /// The next lock: free, then each of [`LOCKS`], then free again.
    pub fn next_lock(&mut self) {
        let locks: Vec<Ratio> = LOCKS
            .iter()
            .filter_map(|(width, height)| Ratio::new(*width, *height))
            .collect();
        let next = match self.lock {
            None => locks.first().copied(),
            Some(lock) => locks
                .iter()
                .position(|ratio| *ratio == lock)
                .and_then(|index| locks.get(index + 1).copied()),
        };
        self.set_lock(next);
    }

    /// Moves the crop to be centred on `point`, as far as the edges allow.
    pub fn centre_on(&mut self, point: Point) {
        self.rect = place(self.rect.size(), self.within, Some(point));
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn picker() -> Picker {
        Picker::new(Size::new(1000, 500), None, None)
    }

    #[test]
    fn pickers_start_in_the_middle() {
        assert_eq!(picker().rect, Rect::new(100, 50, 800, 400));
        let locked = Picker::new(Size::new(1000, 500), None, Ratio::new(1, 1));
        assert_eq!(locked.rect, Rect::new(300, 50, 400, 400));
        let outside = Some(Rect::new(900, 0, 400, 400));
        assert_eq!(Picker::new(Size::new(1000, 500), outside, None), picker());
    }

    #[test]
    fn nudges_move_by_the_step_up_to_the_edges() {
        let mut picker = picker();
        picker.nudge(Direction::Right);
        assert_eq!(picker.rect.left, 150);
        picker.nudge(Direction::Right);
        picker.nudge(Direction::Right);
        assert_eq!(picker.rect.left, 200, "stopped at the edge");
        picker.next_step();
        picker.nudge(Direction::Up);
        assert_eq!(picker.rect.top, 0, "10% of 500 is more than is left");
    }

    #[test]
    fn locked_pickers_keep_their_ratio() {
        let mut picker = picker();
        picker.next_lock();
        assert_eq!(picker.lock, Ratio::new(1, 1));
        assert_eq!(picker.rect.size(), Size::new(400, 400));
        picker.grow();
        assert_eq!(picker.rect.size(), Size::new(450, 450));
        for _ in 0..20 {
            picker.grow();
        }
        assert_eq!(
            picker.rect.size(),
            Size::new(500, 500),
            "as big as the image allows"
        );
        for _ in 0..LOCKS.len() {
            picker.next_lock();
        }
        assert_eq!(picker.lock, None, "the lock cycles back to free");
    }

    #[test]
    fn crops_shrink_to_a_minimum() {
        let mut picker = picker();
        for _ in 0..40 {
            picker.shrink();
        }
        assert_eq!(picker.rect.size(), Size::new(MIN_SIDE, MIN_SIDE));
    }

    #[derive(Clone, Copy, Debug)]
    enum Press {
        Nudge(Direction),
        Grow,
        Shrink,
        Step,
        Lock,
        Centre(u32, u32),
    }

    fn presses() -> impl Strategy<Value = Vec<Press>> {
        let press = prop_oneof![
            Just(Press::Nudge(Direction::Left)),
            Just(Press::Nudge(Direction::Right)),
            Just(Press::Nudge(Direction::Up)),
            Just(Press::Nudge(Direction::Down)),
            Just(Press::Grow),
            Just(Press::Shrink),
            Just(Press::Step),
            Just(Press::Lock),
            (0u32..6000, 0u32..6000).prop_map(|(x, y)| Press::Centre(x, y)),
        ];
        proptest::collection::vec(press, 0..40)
    }

    proptest! {
        #[test]
        fn pickers_stay_inside_and_keep_their_ratio(
            width in 1u32..5000,
            height in 1u32..5000,
            presses in presses(),
        ) {
            let mut picker = Picker::new(Size::new(width, height), None, None);
            for press in presses {
                match press {
                    Press::Nudge(direction) => picker.nudge(direction),
                    Press::Grow => picker.grow(),
                    Press::Shrink => picker.shrink(),
                    Press::Step => picker.next_step(),
                    Press::Lock => picker.next_lock(),
                    Press::Centre(x, y) => picker.centre_on(Point { x, y }),
                }
                prop_assert!(picker.rect.fits(picker.within), "{:?}", picker);
                if let Some(ratio) = picker.lock {
                    let rect = picker.rect;
                    let error = (f64::from(rect.width) * f64::from(ratio.height)
                        - f64::from(rect.height) * f64::from(ratio.width))
                    .abs();
                    prop_assert!(
                        error <= f64::from(ratio.width.max(ratio.height)),
                        "{:?}",
                        picker
                    );
                }
            }
        }

        #[test]
        fn opposite_nudges_undo_each_other_away_from_the_edges(
            // 7 steps of 5% from 40% can't reach an edge.
            presses in proptest::collection::vec(0usize..4, 1..8),
        ) {
            let mut picker = Picker::new(Size::new(10_000, 10_000), Some(Rect::new(4000, 4000, 2000, 2000)), None);
            let start = picker.rect;
            let directions = [Direction::Left, Direction::Right, Direction::Up, Direction::Down];
            let opposite = [Direction::Right, Direction::Left, Direction::Down, Direction::Up];
            for &press in &presses {
                picker.nudge(directions[press]);
            }
            for &press in presses.iter().rev() {
                picker.nudge(opposite[press]);
            }
            prop_assert_eq!(picker.rect, start);
        }
    }
}
