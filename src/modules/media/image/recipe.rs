//! What to do to an image: a [`Recipe`] of fixed slots, applied in a fixed
//! order (orient, rotate and flip, crop, resize, output) and rendered once,
//! with a single lossy encode at the end.
//!
//! A recipe is plain data: parsed from `/img` text ([`super::grammar`]),
//! edited by the panel's buttons, and printed back as its canonical command
//! ([`Recipe::command`]).

use std::fmt;

use serde::{Deserialize, Serialize};

use super::{
    format::ImageFormat,
    geometry::{Edges, Point, Ratio, Rect, Size, Target, place, scaling},
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Recipe {
    pub rotate: Rotation,
    pub flip: Flip,
    pub crop: Option<Crop>,
    pub resize: Option<Resize>,
    pub output: Output,
}

/// A clockwise rotation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum Rotation {
    #[default]
    None,
    Quarter,
    Half,
    ThreeQuarters,
}

impl Rotation {
    pub fn from_degrees(degrees: i32) -> Option<Self> {
        match degrees.rem_euclid(360) {
            0 => Some(Self::None),
            90 => Some(Self::Quarter),
            180 => Some(Self::Half),
            270 => Some(Self::ThreeQuarters),
            _ => None,
        }
    }

    pub fn degrees(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Quarter => 90,
            Self::Half => 180,
            Self::ThreeQuarters => 270,
        }
    }

    /// The size of an image of `size` once rotated.
    pub fn apply(self, size: Size) -> Size {
        match self {
            Self::Quarter | Self::ThreeQuarters => size.transposed(),
            Self::None | Self::Half => size,
        }
    }

    /// This rotation followed by another quarter turn.
    pub fn turned(self) -> Self {
        Self::from_degrees(self.degrees() as i32 + 90).unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Flip {
    /// Left to right, as in a mirror.
    pub horizontal: bool,
    /// Top to bottom.
    pub vertical: bool,
}

/// Which part of an image to keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Crop {
    /// The largest part of this ratio.
    Ratio { ratio: Ratio, anchor: Anchor },
    /// A part of this size.
    Size { size: Size, anchor: Anchor },
    /// Exactly this part.
    Rect(Rect),
    /// All but these edges.
    Edges(Edges),
    /// All but uniform borders.
    Trim,
}

/// Where a crop of a given size falls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Anchor {
    #[default]
    Centre,
    /// Around the most interesting part, as libvips sees it.
    Smart,
}

/// What the engine must find in the image before a crop can be placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// The centre of attention, for a part of this size.
    Attention(Size),
    /// The part inside uniform borders.
    Trim,
}

/// What the engine found, for a [`Lookup`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    Attention(Point),
    /// `None` when the whole image is one colour.
    Trim(Option<Rect>),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CropError {
    #[error("the crop {0} is outside the image ({1})")]
    Outside(String, Size),
    #[error("there is no border to trim")]
    NothingToTrim,
}

impl Crop {
    /// The size of the part kept, if a crop of this kind has one.
    fn size_in(self, image: Size) -> Option<Size> {
        match self {
            Self::Ratio { ratio, .. } => Some(ratio.largest_in(image)),
            Self::Size { size, .. } => Some(Size::new(
                size.width.min(image.width),
                size.height.min(image.height),
            )),
            _ => None,
        }
    }

    /// What the engine must look up in an image of `size` first, if anything.
    pub fn lookup(self, size: Size) -> Option<Lookup> {
        match self {
            Self::Ratio {
                anchor: Anchor::Smart,
                ..
            }
            | Self::Size {
                anchor: Anchor::Smart,
                ..
            } => self.size_in(size).map(Lookup::Attention),
            Self::Trim => Some(Lookup::Trim),
            _ => None,
        }
    }

    /// The part of an image of `size` kept, given what [`Self::lookup`] found.
    pub fn rect(self, size: Size, found: Option<Found>) -> Result<Rect, CropError> {
        match self {
            Self::Ratio { .. } | Self::Size { .. } => {
                let focus = match found {
                    Some(Found::Attention(point)) => Some(point),
                    _ => None,
                };
                let part = self.size_in(size).expect("sized crops have a size");
                Ok(place(part, size, focus))
            }
            Self::Rect(rect) if rect.fits(size) => Ok(rect),
            Self::Rect(rect) => Err(CropError::Outside(rect_text(rect), size)),
            Self::Edges(edges) => Ok(edges.apply(size)),
            Self::Trim => match found {
                Some(Found::Trim(Some(rect))) if rect.fits(size) && !rect.is_whole(size) => {
                    Ok(rect)
                }
                _ => Err(CropError::NothingToTrim),
            },
        }
    }
}

/// A resize: see [`super::geometry::scaling`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Resize {
    pub target: Target,
    /// Whether smaller images are made bigger.
    pub enlarge: bool,
}

/// How the result is written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Output {
    /// The format; by default the input's (see
    /// [`ImageFormat::default_output`]).
    pub format: Option<ImageFormat>,
    pub goal: Option<Goal>,
    /// Whether the metadata is kept (`Some(true)`) or stripped but for the
    /// colour profile (`Some(false)`); by default, as the settings say.
    pub keep_metadata: Option<bool>,
}

/// What the encoder aims for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Goal {
    Quality(Quality),
    /// At most this many bytes.
    Bytes(u64),
}

/// An encoder's quality, 1 to 100.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct Quality(u8);

impl Quality {
    pub const fn new(value: u8) -> Option<Self> {
        if value >= 1 && value <= 100 {
            Some(Self(value))
        } else {
            None
        }
    }

    pub fn get(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for Quality {
    type Error = String;

    fn try_from(value: u8) -> Result<Self, String> {
        Self::new(value).ok_or_else(|| format!("a quality is 1 to 100, not {value}"))
    }
}

impl From<Quality> for u8 {
    fn from(quality: Quality) -> u8 {
        quality.0
    }
}

impl Recipe {
    /// Whether it changes nothing but, maybe, the format.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// The canonical `/img` command for this recipe, without `/img`.
    pub fn command(&self) -> String {
        self.to_string()
    }

    /// The size of the result for an image of `size` (as shown), unless it
    /// depends on what's in the image (a trim) or the crop doesn't fit.
    pub fn result_size(&self, size: Size) -> Option<Size> {
        let mut size = self.rotate.apply(size);
        if let Some(crop) = self.crop {
            if crop == Crop::Trim {
                return None;
            }
            size = crop.rect(size, None).ok()?.size();
        }
        if let Some(resize) = self.resize
            && let Some(scaling) = scaling(size, resize.target, resize.enlarge)
        {
            size = scaling.result();
        }
        Some(size)
    }
}

impl fmt::Display for Recipe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut words = Vec::new();
        if self.rotate != Rotation::None {
            words.push(format!("rotate {}", self.rotate.degrees()));
        }
        if self.flip.horizontal {
            words.push("flip h".to_string());
        }
        if self.flip.vertical {
            words.push("flip v".to_string());
        }
        if let Some(crop) = self.crop {
            words.push(format!("crop {}", crop_text(crop)));
        }
        if let Some(resize) = self.resize {
            words.push(resize_text(resize));
        }
        let output = self.output;
        if let Some(format) = output.format {
            words.push(format.keyword().to_string());
        }
        match output.goal {
            Some(Goal::Quality(quality)) => words.push(format!("q{}", quality.get())),
            Some(Goal::Bytes(bytes)) => words.push(bytes_text(bytes)),
            None => {}
        }
        match output.keep_metadata {
            Some(true) => words.push("keep-meta".to_string()),
            Some(false) => words.push("strip".to_string()),
            None => {}
        }
        f.write_str(&words.join(" "))
    }
}

fn anchor_text(anchor: Anchor) -> &'static str {
    match anchor {
        Anchor::Centre => "",
        Anchor::Smart => " smart",
    }
}

fn rect_text(rect: Rect) -> String {
    format!("{}x{}+{}+{}", rect.width, rect.height, rect.left, rect.top)
}

/// A crop as `/img` takes it, without `crop`.
pub fn crop_text(crop: Crop) -> String {
    match crop {
        Crop::Ratio { ratio, anchor } => format!("{ratio}{}", anchor_text(anchor)),
        Crop::Size { size, anchor } => {
            format!("{}x{}{}", size.width, size.height, anchor_text(anchor))
        }
        Crop::Rect(rect) => rect_text(rect),
        Crop::Edges(edges) => {
            let sides = [
                ("top", edges.top),
                ("right", edges.right),
                ("bottom", edges.bottom),
                ("left", edges.left),
            ];
            sides
                .into_iter()
                .filter(|(_, percent)| *percent > 0)
                .map(|(side, percent)| format!("{side} {percent}%"))
                .collect::<Vec<_>>()
                .join(" ")
        }
        Crop::Trim => "trim".to_string(),
    }
}

/// A resize as `/img` takes it.
pub fn resize_text(resize: Resize) -> String {
    let target = match resize.target {
        Target::Longest(side) => side.to_string(),
        Target::Percent(percent) => format!("{percent}%"),
        Target::Box { size, fill } => format!(
            "{}x{}{}",
            size.width,
            size.height,
            if fill { " fill" } else { "" }
        ),
    };
    if resize.enlarge {
        format!("{target} up")
    } else {
        target
    }
}

/// A size in bytes as `/img` takes it: `2mb`, `500kb`.
pub fn bytes_text(bytes: u64) -> String {
    const MB: u64 = 1024 * 1024;
    if bytes >= MB && bytes.is_multiple_of(MB) {
        format!("{}mb", bytes / MB)
    } else {
        format!("{}kb", bytes.div_ceil(1024))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipes_print_in_canonical_order() {
        let recipe = Recipe {
            rotate: Rotation::Quarter,
            flip: Flip {
                horizontal: true,
                vertical: false,
            },
            crop: Some(Crop::Ratio {
                ratio: Ratio::new(1, 1).unwrap(),
                anchor: Anchor::Smart,
            }),
            resize: Some(Resize {
                target: Target::Longest(1080),
                enlarge: false,
            }),
            output: Output {
                format: Some(ImageFormat::Webp),
                goal: Some(Goal::Quality(Quality::new(80).unwrap())),
                keep_metadata: None,
            },
        };
        assert_eq!(
            recipe.command(),
            "rotate 90 flip h crop 1:1 smart 1080 webp q80"
        );
        assert_eq!(Recipe::default().command(), "");
    }

    #[test]
    fn sizes_print_in_kb_or_mb() {
        assert_eq!(bytes_text(500 * 1024), "500kb");
        assert_eq!(bytes_text(2 * 1024 * 1024), "2mb");
        assert_eq!(bytes_text(1536 * 1024), "1536kb");
    }

    #[test]
    fn crops_are_placed_in_the_image() {
        let size = Size::new(1200, 800);
        let square = Crop::Ratio {
            ratio: Ratio::new(1, 1).unwrap(),
            anchor: Anchor::Smart,
        };
        assert_eq!(
            square.lookup(size),
            Some(Lookup::Attention(Size::new(800, 800)))
        );
        let found = Found::Attention(Point { x: 1100, y: 400 });
        assert_eq!(
            square.rect(size, Some(found)),
            Ok(Rect::new(400, 0, 800, 800))
        );

        let outside = Crop::Rect(Rect::new(1000, 0, 400, 400));
        assert!(matches!(
            outside.rect(size, None),
            Err(CropError::Outside(..))
        ));
        assert_eq!(
            Crop::Trim.rect(size, Some(Found::Trim(None))),
            Err(CropError::NothingToTrim)
        );
    }

    #[test]
    fn result_sizes_are_known_ahead_but_for_trims() {
        let size = |recipe: &str| {
            super::super::grammar::parse(recipe)
                .unwrap()
                .result_size(Size::new(4000, 3000))
        };
        assert_eq!(size("rotate 90 crop 1:1 1080"), Some(Size::new(1080, 1080)));
        assert_eq!(size("crop top 10% 50%"), Some(Size::new(2000, 1350)));
        assert_eq!(size("crop trim"), None);
        assert_eq!(size("crop 100x100+3950+0"), None);
        assert_eq!(size("webp"), Some(Size::new(4000, 3000)));
    }

    #[test]
    fn rotations_turn_clockwise() {
        assert_eq!(Rotation::from_degrees(-90), Some(Rotation::ThreeQuarters));
        assert_eq!(Rotation::ThreeQuarters.turned(), Rotation::None);
        assert_eq!(Rotation::Quarter.apply(Size::new(4, 3)), Size::new(3, 4));
    }

    #[test]
    fn qualities_are_1_to_100() {
        assert!(Quality::new(0).is_none() && Quality::new(101).is_none());
        assert!(serde_json::from_value::<Quality>(serde_json::json!(0)).is_err());
        assert_eq!(
            serde_json::from_value::<Quality>(serde_json::json!(80)).unwrap(),
            Quality::new(80).unwrap()
        );
    }
}
