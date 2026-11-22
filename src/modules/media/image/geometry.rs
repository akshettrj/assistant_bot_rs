//! Sizes and rectangles: where a crop falls and what a resize makes, worked
//! out in Rust so that the engine only applies exact pixel operations (the
//! same ones to every frame of an animation).

use std::fmt;

use serde::{Deserialize, Serialize};

/// An image's dimensions, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

impl Size {
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    pub fn pixels(self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    pub fn transposed(self) -> Self {
        Self::new(self.height, self.width)
    }

    fn longest(self) -> u32 {
        self.width.max(self.height)
    }

    /// This size scaled by `scale`, each side at least a pixel.
    pub fn scaled(self, scale: f64) -> Self {
        let side = |length: u32| ((f64::from(length) * scale).round() as u32).max(1);
        Self::new(side(self.width), side(self.height))
    }
}

impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}×{}", self.width, self.height)
    }
}

/// A position in an image, from its top left corner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Point {
    pub x: u32,
    pub y: u32,
}

/// A rectangle in an image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Rect {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub const fn new(left: u32, top: u32, width: u32, height: u32) -> Self {
        Self {
            left,
            top,
            width,
            height,
        }
    }

    pub fn size(self) -> Size {
        Size::new(self.width, self.height)
    }

    /// Whether it is a non-empty part of an image of `size`.
    pub fn fits(self, size: Size) -> bool {
        self.width > 0
            && self.height > 0
            && u64::from(self.left) + u64::from(self.width) <= u64::from(size.width)
            && u64::from(self.top) + u64::from(self.height) <= u64::from(size.height)
    }

    /// Whether it is the whole of an image of `size`.
    pub fn is_whole(self, size: Size) -> bool {
        self == Self::new(0, 0, size.width, size.height)
    }

    /// This rectangle in the image scaled by `scale`, of size `within`:
    /// still inside it, and at least a pixel.
    pub fn scaled(self, scale: f64, within: Size) -> Self {
        let scale = |length: u32| (f64::from(length) * scale).round() as u32;
        let left = scale(self.left).min(within.width - 1);
        let top = scale(self.top).min(within.height - 1);
        let width = scale(self.width).clamp(1, within.width - left);
        let height = scale(self.height).clamp(1, within.height - top);
        Self::new(left, top, width, height)
    }
}

/// An aspect ratio, in lowest terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Ratio {
    pub width: u32,
    pub height: u32,
}

impl Ratio {
    /// `width:height`, unless one is zero.
    pub fn new(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let divisor = gcd(width, height);
        Some(Self {
            width: width / divisor,
            height: height / divisor,
        })
    }

    /// The largest size of this ratio inside `size`.
    pub fn largest_in(self, size: Size) -> Size {
        let (w, h) = (u64::from(self.width), u64::from(self.height));
        let (width, height) = (u64::from(size.width), u64::from(size.height));
        if width * h <= height * w {
            Size::new(size.width, (width * h / w).max(1) as u32)
        } else {
            Size::new((height * w / h).max(1) as u32, size.height)
        }
    }
}

impl fmt::Display for Ratio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.width, self.height)
    }
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// A rectangle of `size` in an image of `within`, centred on `focus` (by
/// default the image's centre) as far as the image's edges allow.
pub fn place(size: Size, within: Size, focus: Option<Point>) -> Rect {
    let size = Size::new(size.width.min(within.width), size.height.min(within.height));
    let focus = focus.unwrap_or(Point {
        x: within.width / 2,
        y: within.height / 2,
    });
    let start =
        |focus: u32, length: u32, total: u32| focus.saturating_sub(length / 2).min(total - length);
    Rect::new(
        start(focus.x, size.width, within.width),
        start(focus.y, size.height, within.height),
        size.width,
        size.height,
    )
}

/// The edges trimmed off an image, in percent of its width or height.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Edges {
    pub top: u8,
    pub right: u8,
    pub bottom: u8,
    pub left: u8,
}

impl Edges {
    /// Whether something is left of the image.
    pub fn is_valid(self) -> bool {
        u16::from(self.left) + u16::from(self.right) < 100
            && u16::from(self.top) + u16::from(self.bottom) < 100
    }

    /// What is left of an image of `size`.
    pub fn apply(self, size: Size) -> Rect {
        let part = |length: u32, percent: u8| (u64::from(length) * u64::from(percent) / 100) as u32;
        let (left, right) = (part(size.width, self.left), part(size.width, self.right));
        let (top, bottom) = (part(size.height, self.top), part(size.height, self.bottom));
        Rect::new(
            left,
            top,
            (size.width - left - right).max(1),
            (size.height - top - bottom).max(1),
        )
    }
}

/// How big an image is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// The longest side.
    Longest(u32),
    /// A percentage of the size.
    Percent(u16),
    /// Inside a box (`fill: false`), or covering it and cut to it.
    Box { size: Size, fill: bool },
}

/// What a resize does to an image: scale it, then maybe cut it to a box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scaling {
    pub to: Size,
    pub then: Option<Rect>,
}

impl Scaling {
    /// The size of the result.
    pub fn result(self) -> Size {
        self.then.map_or(self.to, Rect::size)
    }
}

/// The smallest longest side of a preview: smaller images are enlarged, up
/// to [`MAX_PREVIEW_ZOOM`] times, so that they can be seen.
const MIN_PREVIEW_SIDE: u32 = 320;
const MAX_PREVIEW_ZOOM: f64 = 8.0;
/// Telegram refuses photos whose sides are more than this many times each
/// other (`PHOTO_INVALID_DIMENSIONS`).
const MAX_PHOTO_RATIO: u32 = 20;

/// How much a preview of an image of `size` is scaled: down to `max_side`,
/// or up to [`MIN_PREVIEW_SIDE`] for small images.
pub fn preview_scale(size: Size, max_side: u32) -> f64 {
    let longest = f64::from(size.longest());
    if longest > f64::from(max_side) {
        f64::from(max_side) / longest
    } else if longest < f64::from(MIN_PREVIEW_SIDE) {
        (f64::from(MIN_PREVIEW_SIDE) / longest).min(MAX_PREVIEW_ZOOM)
    } else {
        1.0
    }
}

/// The canvas an image of `size` is shown on as a Telegram photo: itself,
/// widened or heightened if its sides are too far apart.
pub fn photo_canvas(size: Size) -> Size {
    Size::new(
        size.width.max(size.height.div_ceil(MAX_PHOTO_RATIO)),
        size.height.max(size.width.div_ceil(MAX_PHOTO_RATIO)),
    )
}

/// What resizing an image of `size` to `target` does, if anything. Images
/// aren't enlarged unless `enlarge` (or a percentage over 100) asks.
pub fn scaling(size: Size, target: Target, enlarge: bool) -> Option<Scaling> {
    let ratio = |to: u32, from: u32| f64::from(to) / f64::from(from);
    let (scale, cut) = match target {
        Target::Longest(longest) => (ratio(longest, size.longest()), None),
        Target::Percent(percent) => (f64::from(percent) / 100.0, None),
        Target::Box { size: to, fill } => {
            let (x, y) = (ratio(to.width, size.width), ratio(to.height, size.height));
            if fill {
                (x.max(y), Some(to))
            } else {
                (x.min(y), None)
            }
        }
    };
    let enlarge = enlarge || matches!(target, Target::Percent(percent) if percent > 100);
    let scale = if enlarge { scale } else { scale.min(1.0) };

    let to = size.scaled(scale);
    let then = cut
        .map(|cut| place(cut, to, None))
        .filter(|rect| !rect.is_whole(to));
    (to != size || then.is_some()).then_some(Scaling { to, then })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn ratios_are_reduced() {
        assert_eq!(Ratio::new(16, 9).unwrap().to_string(), "16:9");
        assert_eq!(Ratio::new(1080, 1920).unwrap().to_string(), "9:16");
        assert_eq!(Ratio::new(0, 1), None);
    }

    #[test]
    fn the_largest_ratio_fits_the_image() {
        let square = Ratio::new(1, 1).unwrap();
        assert_eq!(square.largest_in(Size::new(1200, 800)), Size::new(800, 800));
        let tall = Ratio::new(9, 16).unwrap();
        assert_eq!(tall.largest_in(Size::new(1920, 1080)), Size::new(607, 1080));
    }

    #[test]
    fn placed_rectangles_follow_the_focus_up_to_the_edges() {
        let within = Size::new(1000, 500);
        let size = Size::new(400, 500);
        assert_eq!(place(size, within, None), Rect::new(300, 0, 400, 500));
        let focus = |x| Some(Point { x, y: 250 });
        assert_eq!(place(size, within, focus(100)), Rect::new(0, 0, 400, 500));
        assert_eq!(place(size, within, focus(900)), Rect::new(600, 0, 400, 500));
        assert_eq!(place(size, within, focus(450)), Rect::new(250, 0, 400, 500));
    }

    #[test]
    fn edges_are_trimmed_by_percent() {
        let edges = Edges {
            top: 10,
            bottom: 5,
            ..Edges::default()
        };
        assert_eq!(
            edges.apply(Size::new(1000, 1000)),
            Rect::new(0, 100, 1000, 850)
        );
        assert!(
            !Edges {
                left: 60,
                right: 40,
                ..Edges::default()
            }
            .is_valid()
        );
    }

    #[test]
    fn resizes_never_enlarge_unless_asked() {
        let size = Size::new(4000, 3000);
        let longest = |side, enlarge| scaling(size, Target::Longest(side), enlarge);
        assert_eq!(longest(1080, false).unwrap().result(), Size::new(1080, 810));
        assert_eq!(longest(5000, false), None);
        assert_eq!(longest(8000, true).unwrap().result(), Size::new(8000, 6000));
        assert_eq!(
            scaling(size, Target::Percent(150), false).unwrap().result(),
            Size::new(6000, 4500)
        );
        assert_eq!(scaling(size, Target::Percent(100), false), None);
    }

    #[test]
    fn previews_are_scaled_to_be_seen() {
        assert_eq!(preview_scale(Size::new(4000, 3000), 1280), 0.32);
        assert_eq!(preview_scale(Size::new(800, 600), 1280), 1.0);
        assert_eq!(preview_scale(Size::new(160, 100), 1280), 2.0);
        assert_eq!(preview_scale(Size::new(10, 10), 1280), 8.0);
    }

    #[test]
    fn photos_keep_their_sides_within_20_to_1() {
        assert_eq!(photo_canvas(Size::new(1280, 720)), Size::new(1280, 720));
        assert_eq!(photo_canvas(Size::new(1280, 40)), Size::new(1280, 64));
        assert_eq!(photo_canvas(Size::new(8, 1280)), Size::new(64, 1280));
    }

    #[test]
    fn boxes_fit_or_fill() {
        let size = Size::new(4000, 3000);
        let boxed = |fill| {
            scaling(
                size,
                Target::Box {
                    size: Size::new(1000, 1000),
                    fill,
                },
                false,
            )
            .unwrap()
        };
        assert_eq!(boxed(false).result(), Size::new(1000, 750));
        let filled = boxed(true);
        assert_eq!(filled.to, Size::new(1333, 1000));
        assert_eq!(filled.then, Some(Rect::new(166, 0, 1000, 1000)));
    }

    fn sizes() -> impl Strategy<Value = Size> {
        (1u32..5000, 1u32..5000).prop_map(|(w, h)| Size::new(w, h))
    }

    proptest! {
        #[test]
        fn placed_rectangles_stay_inside(
            within in sizes(),
            size in sizes(),
            x in 0u32..6000,
            y in 0u32..6000,
        ) {
            let rect = place(size, within, Some(Point { x, y }));
            prop_assert!(rect.fits(within), "{rect:?} in {within}");
        }

        #[test]
        fn ratio_crops_stay_inside_and_keep_the_ratio(
            within in sizes(),
            w in 1u32..30,
            h in 1u32..30,
        ) {
            let ratio = Ratio::new(w, h).unwrap();
            let size = ratio.largest_in(within);
            prop_assert!(size.width <= within.width && size.height <= within.height);
            // Within a pixel of the ratio.
            let error = (f64::from(size.width) * f64::from(ratio.height)
                - f64::from(size.height) * f64::from(ratio.width))
            .abs();
            prop_assert!(error <= f64::from(ratio.width.max(ratio.height)), "{size} for {ratio}");
        }

        #[test]
        fn trimmed_edges_stay_inside(
            size in sizes(),
            top in 0u8..50,
            right in 0u8..50,
            bottom in 0u8..50,
            left in 0u8..50,
        ) {
            let edges = Edges { top, right, bottom, left };
            prop_assert!(edges.apply(size).fits(size));
        }

        #[test]
        fn scaled_rectangles_stay_inside(
            within in sizes(),
            size in sizes(),
            x in 0u32..6000,
            y in 0u32..6000,
            scale in 0.01f64..1.0,
        ) {
            let rect = place(size, within, Some(Point { x, y }));
            let shown = within.scaled(scale);
            prop_assert!(rect.scaled(scale, shown).fits(shown));
        }

        #[test]
        fn filled_boxes_are_exact(size in sizes(), to in sizes()) {
            let target = Target::Box { size: to, fill: true };
            if let Some(scaling) = scaling(size, target, true) {
                prop_assert_eq!(scaling.result(), to);
            }
        }
    }
}
