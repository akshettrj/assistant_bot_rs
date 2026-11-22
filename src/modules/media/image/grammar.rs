//! `/img` text → [`Recipe`]. Steps may come in any order; the recipe applies
//! them in its own.
//!
//! ```text
//! rotate 90 | 180 | 270 | left | right     flip h | v      mirror
//! crop 1:1 [smart] | crop 800x600 [smart] | crop 800x600+120+40
//! crop top 10% bottom 5% | crop trim | crop square
//! 1080 (longest side) | 50% | 800x600 [fill] | up (may enlarge)
//! jpg | png | webp | avif | jxl | gif      q80 | 500kb | 2mb
//! keep-meta | strip
//! ```

use std::iter::Peekable;

use super::{
    format::ImageFormat,
    geometry::{Edges, Ratio, Rect, Size, Target},
    recipe::{Anchor, Crop, Goal, Quality, Recipe, Resize, Rotation},
};

/// The usage of the steps, for help messages.
pub const STEPS: &str = "rotate 90 · flip h · mirror\ncrop 1:1 [smart] · crop 800x600+120+40 · \
                         crop top 10% bottom 5% · crop trim\n1080 (longest side) · 50% · 800x600 \
                         [fill] · up (may enlarge)\njpg · png · webp · avif · jxl · gif\nq80 · \
                         500kb · 2mb\nkeep-meta · strip";

/// The largest side or size accepted, in pixels.
const MAX_SIDE: u32 = 100_000;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GrammarError {
    #[error("I don't know `{0}`")]
    Unknown(String),
    #[error("`{0}` needs {1}")]
    Missing(&'static str, &'static str),
    #[error("{0} is given twice")]
    Twice(&'static str),
    #[error("{0}")]
    Invalid(String),
}

/// The recipe that `text` describes.
pub fn parse(text: &str) -> Result<Recipe, GrammarError> {
    let lowered = text.to_lowercase();
    let mut words = lowered
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|word| !word.is_empty())
        .peekable();

    let mut recipe = Recipe::default();
    let mut rotated = false;
    let mut enlarge = false;
    while let Some(word) = words.next() {
        match word {
            "rotate" | "rot" | "turn" => {
                flag(&mut rotated, "the rotation")?;
                recipe.rotate = rotation(words.next())?;
            }
            "flip" => match words.next() {
                Some("h" | "horizontal" | "horizontally") => {
                    flag(&mut recipe.flip.horizontal, "flip h")?;
                }
                Some("v" | "vertical" | "vertically") => {
                    flag(&mut recipe.flip.vertical, "flip v")?;
                }
                _ => return Err(GrammarError::Missing("flip", "h or v")),
            },
            "mirror" => flag(&mut recipe.flip.horizontal, "flip h")?,
            "crop" => {
                set(&mut recipe.crop, crop(&mut words)?, "the crop")?;
            }
            "resize" | "size" => {
                let word = words
                    .next()
                    .ok_or(GrammarError::Missing("resize", "a size, e.g. 1080 or 50%"))?;
                let target = target(word, &mut words)?
                    .ok_or_else(|| GrammarError::Unknown(word.to_string()))?;
                set(&mut recipe.resize, resize(target), "the size")?;
            }
            "up" | "enlarge" => flag(&mut enlarge, "up")?,
            "keep-meta" | "keepmeta" | "keep" | "meta" => {
                set(&mut recipe.output.keep_metadata, true, "the metadata")?;
            }
            "strip" | "no-meta" | "nometa" => {
                set(&mut recipe.output.keep_metadata, false, "the metadata")?;
            }
            "q" | "quality" => {
                let value = words
                    .next()
                    .ok_or(GrammarError::Missing("quality", "a number, e.g. q80"))?;
                set(
                    &mut recipe.output.goal,
                    quality(value)?,
                    "the quality or size",
                )?;
            }
            word => {
                if let Some(format) = ImageFormat::from_keyword(word) {
                    set(&mut recipe.output.format, format, "the format")?;
                } else if let Some(value) = word
                    .strip_prefix("q=")
                    .or_else(|| word.strip_prefix('q'))
                    .filter(|value| value.chars().all(|c| c.is_ascii_digit()))
                {
                    set(
                        &mut recipe.output.goal,
                        quality(value)?,
                        "the quality or size",
                    )?;
                } else if let Some(bytes) = bytes(word)? {
                    set(
                        &mut recipe.output.goal,
                        Goal::Bytes(bytes),
                        "the quality or size",
                    )?;
                } else if let Some(target) = target(word, &mut words)? {
                    set(&mut recipe.resize, resize(target), "the size")?;
                } else {
                    return Err(GrammarError::Unknown(word.to_string()));
                }
            }
        }
    }

    if enlarge {
        let resize = recipe
            .resize
            .as_mut()
            .ok_or(GrammarError::Missing("up", "a size, e.g. 4000 up"))?;
        resize.enlarge = true;
    }
    Ok(recipe)
}

fn flag(flag: &mut bool, what: &'static str) -> Result<(), GrammarError> {
    if std::mem::replace(flag, true) {
        return Err(GrammarError::Twice(what));
    }
    Ok(())
}

fn set<T>(slot: &mut Option<T>, value: T, what: &'static str) -> Result<(), GrammarError> {
    if slot.replace(value).is_some() {
        return Err(GrammarError::Twice(what));
    }
    Ok(())
}

fn resize(target: Target) -> Resize {
    Resize {
        target,
        enlarge: false,
    }
}

fn rotation(word: Option<&str>) -> Result<Rotation, GrammarError> {
    let missing = GrammarError::Missing("rotate", "90, 180 or 270");
    let degrees = match word.ok_or(missing.clone())? {
        "right" | "cw" => 90,
        "left" | "ccw" => -90,
        word => word
            .trim_end_matches('°')
            .parse::<i32>()
            .map_err(|_| missing.clone())?,
    };
    Rotation::from_degrees(degrees).ok_or(missing)
}

fn quality(value: &str) -> Result<Goal, GrammarError> {
    value
        .parse::<u8>()
        .ok()
        .and_then(Quality::new)
        .map(Goal::Quality)
        .ok_or_else(|| GrammarError::Invalid(format!("a quality is 1 to 100, not {value}")))
}

/// A size in bytes, `500kb` or `1.5mb`, if `word` is one.
fn bytes(word: &str) -> Result<Option<u64>, GrammarError> {
    let word = word.trim_start_matches(['<', '≤']);
    let units = [
        ("kb", 1024.0),
        ("k", 1024.0),
        ("mb", 1048576.0),
        ("m", 1048576.0),
    ];
    let Some((number, unit)) = units
        .iter()
        .find_map(|(suffix, unit)| Some((word.strip_suffix(suffix)?, *unit)))
    else {
        return Ok(None);
    };
    let Ok(number) = number.parse::<f64>() else {
        return Ok(None);
    };
    let bytes = (number * unit).round();
    if !(1024.0..=50.0 * 1048576.0).contains(&bytes) {
        return Err(GrammarError::Invalid(format!(
            "a size is 1kb to 50mb, not {word}"
        )));
    }
    Ok(Some(bytes as u64))
}

fn side(text: &str) -> Option<u32> {
    text.parse::<u32>()
        .ok()
        .filter(|side| (1..=MAX_SIDE).contains(side))
}

/// `800x600`, if `word` is a size.
fn size(word: &str) -> Option<Size> {
    let (width, height) = word.split_once(['x', '×'])?;
    Some(Size::new(side(width)?, side(height)?))
}

/// A resize target, `1080`, `50%` or `800x600 [fill|fit]`, if `word` is one.
fn target<'a>(
    word: &str,
    words: &mut Peekable<impl Iterator<Item = &'a str>>,
) -> Result<Option<Target>, GrammarError> {
    if let Some(percent) = word.strip_suffix('%') {
        return percent
            .parse::<u16>()
            .ok()
            .filter(|percent| (1..=1000).contains(percent))
            .map(|percent| Some(Target::Percent(percent)))
            .ok_or_else(|| {
                GrammarError::Invalid(format!("a percentage is 1% to 1000%, not {word}"))
            });
    }
    if let Some(side) = side(word) {
        return Ok(Some(Target::Longest(side)));
    }
    let Some(size) = size(word) else {
        return Ok(None);
    };
    let fill = match words.peek() {
        Some(&"fill") => true,
        Some(&"fit") => false,
        _ => return Ok(Some(Target::Box { size, fill: false })),
    };
    words.next();
    Ok(Some(Target::Box { size, fill }))
}

fn anchor<'a>(words: &mut Peekable<impl Iterator<Item = &'a str>>) -> Anchor {
    let anchor = match words.peek() {
        Some(&("smart" | "auto")) => Anchor::Smart,
        Some(&("centre" | "center" | "middle")) => Anchor::Centre,
        _ => return Anchor::Centre,
    };
    words.next();
    anchor
}

fn crop<'a>(words: &mut Peekable<impl Iterator<Item = &'a str>>) -> Result<Crop, GrammarError> {
    const WHAT: &str =
        "a ratio (1:1), a size (800x600), a rectangle (800x600+120+40), edges (top 10%) or trim";
    let word = words.next().ok_or(GrammarError::Missing("crop", WHAT))?;
    if word == "trim" {
        return Ok(Crop::Trim);
    }
    if word == "square" {
        let ratio = Ratio::new(1, 1).expect("1:1 is a ratio");
        return Ok(Crop::Ratio {
            ratio,
            anchor: anchor(words),
        });
    }
    if let Some((width, height)) = word.split_once(':') {
        let ratio = side(width)
            .zip(side(height))
            .and_then(|(width, height)| Ratio::new(width, height))
            .ok_or_else(|| GrammarError::Invalid(format!("`{word}` is not a ratio")))?;
        return Ok(Crop::Ratio {
            ratio,
            anchor: anchor(words),
        });
    }
    if is_side(word) {
        return edges(word, words).map(Crop::Edges);
    }
    let mut parts = word.split('+');
    let size = parts
        .next()
        .and_then(size)
        .ok_or(GrammarError::Missing("crop", WHAT))?;
    let offsets: Vec<_> = parts.collect();
    match offsets[..] {
        [] => Ok(Crop::Size {
            size,
            anchor: anchor(words),
        }),
        [left, top] => {
            let offset = |text: &str| {
                text.parse::<u32>()
                    .map_err(|_| GrammarError::Invalid(format!("`{word}` is not a rectangle")))
            };
            Ok(Crop::Rect(Rect::new(
                offset(left)?,
                offset(top)?,
                size.width,
                size.height,
            )))
        }
        _ => Err(GrammarError::Invalid(format!(
            "`{word}` is not a rectangle: write WxH+X+Y"
        ))),
    }
}

fn is_side(word: &str) -> bool {
    matches!(word, "top" | "right" | "bottom" | "left")
}

/// `top 10% bottom 5%`, starting with the side `first`.
fn edges<'a>(
    first: &str,
    words: &mut Peekable<impl Iterator<Item = &'a str>>,
) -> Result<Edges, GrammarError> {
    let mut edges = Edges::default();
    let mut side = Some(first.to_string());
    while let Some(name) = side.take() {
        let percent = words
            .next()
            .and_then(|word| word.trim_end_matches('%').parse::<u8>().ok())
            .filter(|percent| *percent < 100)
            .ok_or_else(|| {
                GrammarError::Invalid(format!("`crop {name}` needs a percentage, e.g. 10%"))
            })?;
        let edge = match name.as_str() {
            "top" => &mut edges.top,
            "right" => &mut edges.right,
            "bottom" => &mut edges.bottom,
            _ => &mut edges.left,
        };
        if *edge != 0 {
            return Err(GrammarError::Twice("an edge"));
        }
        *edge = percent;
        if words.peek().is_some_and(|word| is_side(word)) {
            side = words.next().map(str::to_string);
        }
    }
    if !edges.is_valid() {
        return Err(GrammarError::Invalid(
            "the edges leave nothing of the image".to_string(),
        ));
    }
    Ok(edges)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::modules::media::image::recipe::{Flip, Output};

    #[test]
    fn steps_come_in_any_order() {
        let recipe = parse("WebP q80 1080 crop 1:1 smart rotate left").unwrap();
        assert_eq!(recipe.command(), "rotate 270 crop 1:1 smart 1080 webp q80");
    }

    #[test]
    fn crops_take_ratios_sizes_rectangles_edges_and_trim() {
        let crop = |text: &str| parse(&format!("crop {text}")).unwrap().crop.unwrap();
        assert_eq!(
            crop("16:9"),
            Crop::Ratio {
                ratio: Ratio::new(16, 9).unwrap(),
                anchor: Anchor::Centre
            }
        );
        assert_eq!(
            crop("square smart"),
            Crop::Ratio {
                ratio: Ratio::new(1, 1).unwrap(),
                anchor: Anchor::Smart
            }
        );
        assert_eq!(
            crop("800x600"),
            Crop::Size {
                size: Size::new(800, 600),
                anchor: Anchor::Centre
            }
        );
        assert_eq!(
            crop("800x600+120+40"),
            Crop::Rect(Rect::new(120, 40, 800, 600))
        );
        assert_eq!(
            crop("top 10% bottom 5"),
            Crop::Edges(Edges {
                top: 10,
                bottom: 5,
                ..Edges::default()
            })
        );
        assert_eq!(crop("trim"), Crop::Trim);
    }

    #[test]
    fn resizes_take_sides_percentages_and_boxes() {
        let resize = |text: &str| parse(text).unwrap().resize.unwrap();
        assert_eq!(resize("1080").target, Target::Longest(1080));
        assert_eq!(resize("resize 50%").target, Target::Percent(50));
        assert_eq!(
            resize("800x600 fill"),
            Resize {
                target: Target::Box {
                    size: Size::new(800, 600),
                    fill: true
                },
                enlarge: false
            }
        );
        assert!(resize("4000 up").enlarge);
    }

    #[test]
    fn outputs_take_formats_qualities_sizes_and_metadata() {
        let output = |text: &str| parse(text).unwrap().output;
        assert_eq!(
            output("jpeg q=90 strip"),
            Output {
                format: Some(ImageFormat::Jpeg),
                goal: Some(Goal::Quality(Quality::new(90).unwrap())),
                keep_metadata: Some(false),
            }
        );
        assert_eq!(output("500kb").goal, Some(Goal::Bytes(500 * 1024)));
        assert_eq!(output("<1.5mb").goal, Some(Goal::Bytes(1536 * 1024)));
        assert_eq!(
            output("quality 70").goal,
            Some(Goal::Quality(Quality::new(70).unwrap()))
        );
        assert_eq!(output("keep-meta").keep_metadata, Some(true));
    }

    #[test]
    fn mistakes_are_explained() {
        let error = |text: &str| parse(text).unwrap_err().to_string();
        assert_eq!(error("sharpen"), "I don't know `sharpen`");
        assert_eq!(error("rotate 45"), "`rotate` needs 90, 180 or 270");
        assert_eq!(error("webp png"), "the format is given twice");
        assert_eq!(error("q80 500kb"), "the quality or size is given twice");
        assert_eq!(error("q0"), "a quality is 1 to 100, not 0");
        assert_eq!(
            error("crop left 60% right 40%"),
            "the edges leave nothing of the image"
        );
        assert_eq!(error("up"), "`up` needs a size, e.g. 4000 up");
        assert!(error("crop").starts_with("`crop` needs a ratio"));
        assert_eq!(error("heic"), "I don't know `heic`");
    }

    #[test]
    fn mirror_is_a_horizontal_flip() {
        assert_eq!(
            parse("mirror flip v").unwrap().flip,
            Flip {
                horizontal: true,
                vertical: true
            }
        );
    }

    fn recipes() -> impl Strategy<Value = Recipe> {
        let rotation = prop_oneof![
            Just(Rotation::None),
            Just(Rotation::Quarter),
            Just(Rotation::Half),
            Just(Rotation::ThreeQuarters),
        ];
        let dims = (1u32..5000, 1u32..5000);
        let anchor = prop_oneof![Just(Anchor::Centre), Just(Anchor::Smart)];
        let crop = prop_oneof![
            (1u32..30, 1u32..30, anchor.clone()).prop_map(|(w, h, anchor)| Crop::Ratio {
                ratio: Ratio::new(w, h).unwrap(),
                anchor
            }),
            (dims.clone(), anchor).prop_map(|((w, h), anchor)| Crop::Size {
                size: Size::new(w, h),
                anchor
            }),
            (dims.clone(), 0u32..5000, 0u32..5000)
                .prop_map(|((w, h), x, y)| Crop::Rect(Rect::new(x, y, w, h))),
            (0u8..50, 0u8..50, 0u8..50, 0u8..50)
                .prop_filter("some edge", |(t, r, b, l)| t + r + b + l > 0)
                .prop_map(|(top, right, bottom, left)| Crop::Edges(Edges {
                    top,
                    right,
                    bottom,
                    left
                })),
            Just(Crop::Trim),
        ];
        let target = prop_oneof![
            (1u32..10000).prop_map(Target::Longest),
            (1u16..1000).prop_map(Target::Percent),
            (dims, any::<bool>()).prop_map(|((w, h), fill)| Target::Box {
                size: Size::new(w, h),
                fill
            }),
        ];
        let goal = prop_oneof![
            (1u8..=100).prop_map(|q| Goal::Quality(Quality::new(q).unwrap())),
            (1u64..50000).prop_map(|kb| Goal::Bytes(kb * 1024)),
        ];
        (
            rotation,
            any::<(bool, bool)>(),
            proptest::option::of(crop),
            proptest::option::of((target, any::<bool>())),
            proptest::option::of(proptest::sample::select(ImageFormat::OUTPUTS.to_vec())),
            proptest::option::of(goal),
            proptest::option::of(any::<bool>()),
        )
            .prop_map(
                |(rotate, (horizontal, vertical), crop, resize, format, goal, keep_metadata)| {
                    Recipe {
                        rotate,
                        flip: Flip {
                            horizontal,
                            vertical,
                        },
                        crop,
                        resize: resize.map(|(target, enlarge)| Resize { target, enlarge }),
                        output: Output {
                            format,
                            goal,
                            keep_metadata,
                        },
                    }
                },
            )
    }

    proptest! {
        #[test]
        fn printed_recipes_parse_back(recipe in recipes()) {
            let command = recipe.command();
            prop_assert_eq!(parse(&command), Ok(recipe), "{}", command);
        }
    }
}
