//! The image panel, without Telegram's API: the buttons' actions and their
//! callback data, the keyboard of each menu, the text, and what the buttons
//! and typed answers do to a recipe. Every button sets what an `/img` step
//! would, and the panel shows the steps as that command.

use teloxide::{
    types::{InlineKeyboardButton, InlineKeyboardMarkup},
    utils::html::{bold, code_inline, escape},
};

use super::{
    format::ImageFormat,
    geometry::{Ratio, Target},
    grammar,
    picker::{Direction, Picker},
    recipe::{
        Anchor, Crop, Goal, Quality, Recipe, Resize, Rotation, bytes_text, crop_text, resize_text,
    },
};
use crate::modules::media::session::State;

/// The start of every media button's callback data.
pub const CALLBACK_PREFIX: &str = "media:";
/// The button under a result, which opens a panel on it.
pub const EDIT_RESULT: &str = "media:edit";
/// Telegram's limit on callback data.
const MAX_CALLBACK_DATA: usize = 64;

/// The ratios offered.
const RATIOS: [(u32, u32); 5] = [(1, 1), (4, 5), (3, 2), (16, 9), (9, 16)];
const PERCENTS: [u16; 3] = [25, 50, 75];
const SIDES: [u32; 4] = [1080, 1600, 2048, 4096];
const QUALITIES: [u8; 8] = [95, 90, 85, 80, 70, 60, 50, 40];
const TARGETS_KB: [u64; 4] = [200, 500, 1024, 2048];

/// Which menu the keyboard shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Main,
    Crop,
    Size,
    Format,
    Quality,
}

/// What a typed answer sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// Every step, replacing the recipe.
    Steps,
    Crop,
    Size,
    Quality,
}

/// What a button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Show(View),
    Ask(Slot),
    Rotate,
    Mirror,
    Flip,
    Metadata,
    Reset,
    Apply,
    Close,
    Ratio(Ratio),
    Anchor,
    Trim,
    NoCrop,
    Resize(Target),
    NoResize,
    /// `None`: the input's.
    Format(Option<ImageFormat>),
    Goal(Goal),
    NoGoal,
    /// The crop picker's buttons.
    Pick(Pick),
    /// What the image is: format, size, an EXIF summary.
    Info,
    /// Every tag of its metadata.
    Exif,
}

/// What a crop picker's button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// Opens the picker, from the crop menu.
    Open,
    Nudge(Direction),
    Grow,
    Shrink,
    Step,
    Lock,
    /// Centres the crop on what matters.
    Smart,
    /// Renders the preview now.
    Preview,
    /// Writes the crop to the recipe and closes the picker.
    Use,
    /// Closes the picker, leaving the recipe as it was.
    Back,
}

impl Pick {
    const ALL: [Self; 13] = [
        Self::Open,
        Self::Nudge(Direction::Left),
        Self::Nudge(Direction::Right),
        Self::Nudge(Direction::Up),
        Self::Nudge(Direction::Down),
        Self::Grow,
        Self::Shrink,
        Self::Step,
        Self::Lock,
        Self::Smart,
        Self::Preview,
        Self::Use,
        Self::Back,
    ];

    fn code(self) -> char {
        match self {
            Self::Open => 'o',
            Self::Nudge(Direction::Left) => 'l',
            Self::Nudge(Direction::Right) => 'r',
            Self::Nudge(Direction::Up) => 'u',
            Self::Nudge(Direction::Down) => 'd',
            Self::Grow => 'g',
            Self::Shrink => 's',
            Self::Step => 't',
            Self::Lock => 'a',
            Self::Smart => '!',
            Self::Preview => 'p',
            Self::Use => 'y',
            Self::Back => 'n',
        }
    }

    fn from_code(code: char) -> Option<Self> {
        Self::ALL.into_iter().find(|pick| pick.code() == code)
    }

    /// What this button does to `picker` by itself; `false` for the ones
    /// that need more (the image, the recipe, the chat).
    pub fn edit(self, picker: &mut Picker) -> bool {
        match self {
            Self::Nudge(direction) => picker.nudge(direction),
            Self::Grow => picker.grow(),
            Self::Shrink => picker.shrink(),
            Self::Step => picker.next_step(),
            Self::Lock => picker.next_lock(),
            Self::Open | Self::Smart | Self::Preview | Self::Use | Self::Back => return false,
        }
        true
    }
}

impl View {
    fn code(self) -> char {
        match self {
            Self::Main => 'm',
            Self::Crop => 'c',
            Self::Size => 's',
            Self::Format => 'f',
            Self::Quality => 'q',
        }
    }

    fn from_code(code: char) -> Option<Self> {
        [
            Self::Main,
            Self::Crop,
            Self::Size,
            Self::Format,
            Self::Quality,
        ]
        .into_iter()
        .find(|view| view.code() == code)
    }
}

impl Slot {
    fn code(self) -> char {
        match self {
            Self::Steps => 's',
            Self::Crop => 'c',
            Self::Size => 'z',
            Self::Quality => 'q',
        }
    }

    fn from_code(code: char) -> Option<Self> {
        [Self::Steps, Self::Crop, Self::Size, Self::Quality]
            .into_iter()
            .find(|slot| slot.code() == code)
    }

    /// The question asked.
    pub fn question(self) -> &'static str {
        match self {
            Self::Steps => {
                "Send the steps, e.g. crop 1:1 smart 1080 webp q80. They replace the current ones."
            }
            Self::Crop => {
                "Send a crop: a ratio (4:3), a size (800x600), a rectangle (800x600+120+40), edges \
                 (top 10% bottom 5%) or trim. Add smart to centre a ratio or size on what matters."
            }
            Self::Size => {
                "Send a size: the longest side (1080), a percentage (50%) or a box (800x600, or \
                 800x600 fill to cut it to the box). Add up to enlarge smaller images."
            }
            Self::Quality => "Send a quality (q80) or a size to fit in (500kb, 2mb).",
        }
    }

    pub fn placeholder(self) -> &'static str {
        match self {
            Self::Steps => "crop 1:1 smart 1080 webp q80",
            Self::Crop => "800x600+120+40",
            Self::Size => "1080",
            Self::Quality => "500kb",
        }
    }
}

impl Action {
    /// The action's part of the callback data.
    fn code(self) -> String {
        match self {
            Self::Show(view) => format!("v{}", view.code()),
            Self::Ask(slot) => format!("a{}", slot.code()),
            Self::Rotate => "r".into(),
            Self::Mirror => "fh".into(),
            Self::Flip => "fv".into(),
            Self::Metadata => "m".into(),
            Self::Reset => "x".into(),
            Self::Apply => "ok".into(),
            Self::Close => "cl".into(),
            Self::Ratio(ratio) => format!("c{ratio}"),
            Self::Anchor => "ca".into(),
            Self::Trim => "ct".into(),
            Self::NoCrop => "c0".into(),
            Self::Resize(Target::Percent(percent)) => format!("s{percent}%"),
            Self::Resize(Target::Longest(side)) => format!("s{side}"),
            Self::Resize(Target::Box { size, fill }) => {
                format!(
                    "s{}x{}{}",
                    size.width,
                    size.height,
                    if fill { "f" } else { "" }
                )
            }
            Self::NoResize => "s0".into(),
            Self::Format(Some(format)) => format!("f{}", format.keyword()),
            Self::Format(None) => "f-".into(),
            Self::Goal(Goal::Quality(quality)) => format!("q{}", quality.get()),
            Self::Goal(Goal::Bytes(bytes)) => format!("b{}", bytes.div_ceil(1024)),
            Self::NoGoal => "q0".into(),
            Self::Pick(pick) => format!("p{}", pick.code()),
            Self::Info => "i".into(),
            Self::Exif => "e".into(),
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        let simple = match code {
            "r" => Some(Self::Rotate),
            "fh" => Some(Self::Mirror),
            "fv" => Some(Self::Flip),
            "m" => Some(Self::Metadata),
            "x" => Some(Self::Reset),
            "ok" => Some(Self::Apply),
            "cl" => Some(Self::Close),
            "ca" => Some(Self::Anchor),
            "ct" => Some(Self::Trim),
            "c0" => Some(Self::NoCrop),
            "s0" => Some(Self::NoResize),
            "f-" => Some(Self::Format(None)),
            "q0" => Some(Self::NoGoal),
            "i" => Some(Self::Info),
            "e" => Some(Self::Exif),
            _ => None,
        };
        if simple.is_some() {
            return simple;
        }
        let mut chars = code.chars();
        let (kind, rest) = (chars.next()?, chars.as_str());
        let single = || {
            let mut chars = rest.chars();
            let code = chars.next()?;
            chars.next().is_none().then_some(code)
        };
        match kind {
            'v' => single().and_then(View::from_code).map(Self::Show),
            'a' => single().and_then(Slot::from_code).map(Self::Ask),
            'p' => single().and_then(Pick::from_code).map(Self::Pick),
            'c' => {
                let (width, height) = rest.split_once(':')?;
                Ratio::new(width.parse().ok()?, height.parse().ok()?).map(Self::Ratio)
            }
            's' => {
                let (rest, fill) = match rest.strip_suffix('f') {
                    Some(rest) => (rest, true),
                    None => (rest, false),
                };
                let target = if let Some(percent) = rest.strip_suffix('%') {
                    Target::Percent(percent.parse().ok()?)
                } else if let Some((width, height)) = rest.split_once('x') {
                    let size =
                        super::geometry::Size::new(width.parse().ok()?, height.parse().ok()?);
                    Target::Box { size, fill }
                } else {
                    Target::Longest(rest.parse().ok()?)
                };
                Some(Self::Resize(target))
            }
            'f' => ImageFormat::from_keyword(rest).map(|format| Self::Format(Some(format))),
            'q' => {
                Quality::new(rest.parse().ok()?).map(|quality| Self::Goal(Goal::Quality(quality)))
            }
            'b' => {
                let kb: u64 = rest.parse().ok()?;
                (kb > 0).then(|| Self::Goal(Goal::Bytes(kb * 1024)))
            }
            _ => None,
        }
    }

    /// The callback data of this action on session `session`.
    pub fn data(self, session: i32) -> String {
        let data = format!("{CALLBACK_PREFIX}{session}:{}", self.code());
        debug_assert!(data.len() <= MAX_CALLBACK_DATA, "{data}");
        data
    }

    /// The session and action of a button's callback data.
    pub fn parse(data: &str) -> Option<(i32, Self)> {
        let (session, code) = data.strip_prefix(CALLBACK_PREFIX)?.split_once(':')?;
        Some((session.parse().ok()?, Self::from_code(code)?))
    }

    /// What this action does to `recipe`; `false` if it doesn't edit the
    /// recipe (menus, questions, apply, close). Metadata is kept by default
    /// when `keep_by_default`.
    pub fn edit(self, recipe: &mut Recipe, keep_by_default: bool) -> bool {
        match self {
            Self::Show(_)
            | Self::Ask(_)
            | Self::Apply
            | Self::Close
            | Self::Pick(_)
            | Self::Info
            | Self::Exif => {
                return false;
            }
            Self::Rotate => recipe.rotate = recipe.rotate.turned(),
            Self::Mirror => recipe.flip.horizontal = !recipe.flip.horizontal,
            Self::Flip => recipe.flip.vertical = !recipe.flip.vertical,
            Self::Metadata => {
                let keep = !recipe.output.keep_metadata.unwrap_or(keep_by_default);
                recipe.output.keep_metadata = (keep != keep_by_default).then_some(keep);
            }
            Self::Reset => *recipe = Recipe::default(),
            Self::Ratio(ratio) => {
                let anchor = anchor(recipe.crop).unwrap_or_default();
                recipe.crop = Some(Crop::Ratio { ratio, anchor });
            }
            Self::Anchor => match &mut recipe.crop {
                Some(Crop::Ratio { anchor, .. } | Crop::Size { anchor, .. }) => {
                    *anchor = match anchor {
                        Anchor::Centre => Anchor::Smart,
                        Anchor::Smart => Anchor::Centre,
                    };
                }
                _ => return false,
            },
            Self::Trim => recipe.crop = Some(Crop::Trim),
            Self::NoCrop => recipe.crop = None,
            Self::Resize(target) => {
                recipe.resize = Some(Resize {
                    target,
                    enlarge: false,
                });
            }
            Self::NoResize => recipe.resize = None,
            Self::Format(format) => recipe.output.format = format,
            Self::Goal(goal) => recipe.output.goal = Some(goal),
            Self::NoGoal => recipe.output.goal = None,
        }
        true
    }
}

fn anchor(crop: Option<Crop>) -> Option<Anchor> {
    match crop? {
        Crop::Ratio { anchor, .. } | Crop::Size { anchor, .. } => Some(anchor),
        _ => None,
    }
}

/// A typed answer for `slot`, applied to `recipe`; else why it can't be.
pub fn answer(slot: Slot, text: &str, recipe: &mut Recipe) -> Result<(), String> {
    let text = text.trim();
    let parse = |text: &str| grammar::parse(text).map_err(|error| error.to_string());
    match slot {
        Slot::Steps => *recipe = parse(text)?,
        Slot::Crop => {
            let steps = if text.to_lowercase().starts_with("crop") {
                text.to_string()
            } else {
                format!("crop {text}")
            };
            recipe.crop = parse(&steps)?.crop;
        }
        Slot::Size => {
            let steps = text.trim_start_matches("resize").trim();
            recipe.resize = Some(
                parse(steps)?
                    .resize
                    .ok_or("that isn't a size: e.g. 1080, 50% or 800x600")?,
            );
        }
        Slot::Quality => {
            // A bare number is a quality here, not a size.
            let steps = if text.chars().all(|c| c.is_ascii_digit()) {
                format!("q{text}")
            } else {
                text.to_string()
            };
            recipe.output.goal = Some(
                parse(&steps)?
                    .output
                    .goal
                    .ok_or("that isn't a quality or a size: e.g. q80 or 500kb")?,
            );
        }
    }
    Ok(())
}

/// The panel's text.
pub fn text(state: &State, keep_by_default: bool) -> String {
    let input = state.input();
    let probe = &input.probe;
    let recipe = &state.recipe;
    let name = input.name.as_deref().map_or_else(
        || "🖼 Image".to_string(),
        |name| format!("🖼 {}", bold(&escape(name))),
    );
    let frames = if probe.is_animated() {
        format!(" · {} frames", probe.frames)
    } else {
        String::new()
    };
    let mut lines = vec![
        name,
        format!(
            "{} · {} · {}{frames}",
            probe.format,
            probe.size,
            human_bytes(probe.bytes)
        ),
    ];
    if input.compressed {
        lines.push(
            "ℹ️ Telegram compressed this photo: send it as a file for the original quality.".into(),
        );
    }
    lines.push(String::new());

    let command = recipe.command();
    lines.push(if command.is_empty() {
        format!("{}: none yet, pick some below", bold("Steps"))
    } else {
        format!(
            "{}: {}",
            bold("Steps"),
            code_inline(&format!("/img {command}"))
        )
    });
    let format = recipe
        .output
        .format
        .unwrap_or_else(|| probe.format.default_output());
    let size = recipe.result_size(probe.size).map_or_else(
        || "its size once trimmed".to_string(),
        |size| size.to_string(),
    );
    let keep = recipe.output.keep_metadata.unwrap_or(keep_by_default);
    lines.push(format!(
        "{}: {format} · {size} · metadata {}",
        bold("Result"),
        if keep { "kept" } else { "stripped" }
    ));
    lines.join("\n")
}

/// `214 KB`, `1.8 MB`.
pub fn human_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let value = bytes as f64;
    if value < KB {
        format!("{bytes} B")
    } else if value < KB * KB {
        format!("{:.0} KB", value / KB)
    } else {
        format!("{:.1} MB", value / KB / KB)
    }
}

/// The keyboard of `view` for session `id`.
pub fn keyboard(id: i32, state: &State, view: View, keep_by_default: bool) -> InlineKeyboardMarkup {
    let recipe = &state.recipe;
    let button =
        |label: String, action: Action| InlineKeyboardButton::callback(label, action.data(id));
    let pick = |chosen: bool, label: &str| {
        if chosen {
            format!("• {label}")
        } else {
            label.to_string()
        }
    };
    let back = || button("⬅️ Back".into(), Action::Show(View::Main));

    let rows: Vec<Vec<InlineKeyboardButton>> = match view {
        View::Main => {
            let rotation = match recipe.rotate {
                Rotation::None => "🔄 Rotate".to_string(),
                rotation => format!("🔄 Rotate: {}°", rotation.degrees()),
            };
            let crop = recipe.crop.map_or_else(
                || "✂️ Crop ▸".to_string(),
                |crop| format!("✂️ Crop: {} ▸", crop_text(crop)),
            );
            let size = recipe.resize.map_or_else(
                || "📐 Resize ▸".to_string(),
                |resize| format!("📐 Resize: {} ▸", resize_text(resize)),
            );
            let format = recipe.output.format.map_or_else(
                || "🖼 Format ▸".to_string(),
                |format| format!("🖼 Format: {format} ▸"),
            );
            let quality = match recipe.output.goal {
                None => "🗜 Quality ▸".to_string(),
                Some(Goal::Quality(quality)) => format!("🗜 Quality: q{} ▸", quality.get()),
                Some(Goal::Bytes(bytes)) => format!("🗜 Size: ≤ {} ▸", bytes_text(bytes)),
            };
            let keep = recipe.output.keep_metadata.unwrap_or(keep_by_default);
            vec![
                vec![
                    button(rotation, Action::Rotate),
                    button(pick(recipe.flip.horizontal, "↔️ Mirror"), Action::Mirror),
                    button(pick(recipe.flip.vertical, "↕️ Flip"), Action::Flip),
                ],
                vec![
                    button(crop, Action::Show(View::Crop)),
                    button(size, Action::Show(View::Size)),
                ],
                vec![
                    button(format, Action::Show(View::Format)),
                    button(quality, Action::Show(View::Quality)),
                ],
                vec![
                    button(
                        if keep {
                            "🏷 Metadata: kept"
                        } else {
                            "🏷 Metadata: stripped"
                        }
                        .into(),
                        Action::Metadata,
                    ),
                    button("ℹ️ Info".into(), Action::Info),
                ],
                vec![button("⌨️ Type steps…".into(), Action::Ask(Slot::Steps))],
                vec![
                    button("↩️ Reset".into(), Action::Reset),
                    button("❌ Close".into(), Action::Close),
                    button("✅ Apply".into(), Action::Apply),
                ],
            ]
        }
        View::Crop => {
            let ratios = RATIOS
                .into_iter()
                .filter_map(|(width, height)| Ratio::new(width, height))
                .map(|ratio| {
                    let chosen =
                        matches!(recipe.crop, Some(Crop::Ratio { ratio: r, .. }) if r == ratio);
                    button(pick(chosen, &ratio.to_string()), Action::Ratio(ratio))
                })
                .collect();
            let mut rows = vec![ratios];
            if let Some(anchor) = anchor(recipe.crop) {
                rows.push(vec![button(
                    pick(anchor == Anchor::Smart, "🎯 Smart: on what matters"),
                    Action::Anchor,
                )]);
            }
            rows.push(vec![
                button(
                    pick(recipe.crop == Some(Crop::Trim), "🔲 Trim borders"),
                    Action::Trim,
                ),
                button("⌨️ Type a crop…".into(), Action::Ask(Slot::Crop)),
            ]);
            rows.push(vec![button(
                "🎯 Pick the area…".into(),
                Action::Pick(Pick::Open),
            )]);
            rows.push(vec![button("🗑 No crop".into(), Action::NoCrop), back()]);
            rows
        }
        View::Size => {
            let target = recipe.resize.map(|resize| resize.target);
            let choice = |target_offered: Target, label: String| {
                button(
                    pick(target == Some(target_offered), &label),
                    Action::Resize(target_offered),
                )
            };
            vec![
                PERCENTS
                    .into_iter()
                    .map(|percent| choice(Target::Percent(percent), format!("{percent}%")))
                    .collect(),
                SIDES
                    .into_iter()
                    .map(|side| choice(Target::Longest(side), side.to_string()))
                    .collect(),
                vec![button("⌨️ Type a size…".into(), Action::Ask(Slot::Size))],
                vec![button("🗑 Keep the size".into(), Action::NoResize), back()],
            ]
        }
        View::Format => {
            let input = state.input().probe.format;
            let chosen = recipe.output.format;
            let same = format!("Same ({})", input.default_output());
            let mut formats: Vec<_> = ImageFormat::OUTPUTS
                .into_iter()
                .map(|format| {
                    button(
                        pick(chosen == Some(format), format.name()),
                        Action::Format(Some(format)),
                    )
                })
                .collect();
            let second = formats.split_off(3);
            vec![
                vec![button(pick(chosen.is_none(), &same), Action::Format(None))],
                formats,
                second,
                vec![back()],
            ]
        }
        View::Quality => {
            let goal = recipe.output.goal;
            let qualities: Vec<_> = QUALITIES
                .into_iter()
                .filter_map(Quality::new)
                .map(|quality| {
                    let offered = Goal::Quality(quality);
                    button(
                        pick(goal == Some(offered), &format!("q{}", quality.get())),
                        Action::Goal(offered),
                    )
                })
                .collect();
            let (best, rest) = qualities.split_at(4);
            let targets = TARGETS_KB
                .into_iter()
                .map(|kb| {
                    let offered = Goal::Bytes(kb * 1024);
                    let label = format!("≤ {}", human_bytes(kb * 1024));
                    button(pick(goal == Some(offered), &label), Action::Goal(offered))
                })
                .collect();
            vec![
                best.to_vec(),
                rest.to_vec(),
                targets,
                vec![button(
                    "⌨️ Type a quality or size…".into(),
                    Action::Ask(Slot::Quality),
                )],
                vec![button("🗑 Default".into(), Action::NoGoal), back()],
            ]
        }
    };
    InlineKeyboardMarkup::new(rows)
}

/// The crop picker's caption: the crop in the image's pixels.
pub fn picker_caption(picker: &Picker) -> String {
    let rect = picker.rect;
    let lock = picker
        .lock
        .map_or_else(|| "free".to_string(), |ratio| ratio.to_string());
    format!(
        "✂️ {} {} at {},{} of {}\nStep {}% · ratio {lock}\nThe bright part is kept; the preview \
         follows a moment after your last press.",
        bold("Crop"),
        rect.size(),
        rect.left,
        rect.top,
        picker.within,
        picker.step.percent(),
    )
}

/// The crop picker's keyboard, for session `id`.
pub fn picker_keyboard(id: i32, picker: &Picker) -> InlineKeyboardMarkup {
    let button = |label: String, pick: Pick| {
        InlineKeyboardButton::callback(label, Action::Pick(pick).data(id))
    };
    let lock = picker.lock.map_or_else(
        || "🔓 Ratio: free".to_string(),
        |ratio| format!("🔒 Ratio: {ratio}"),
    );
    InlineKeyboardMarkup::new([
        vec![
            button("⬅️".into(), Pick::Nudge(Direction::Left)),
            button("⬆️".into(), Pick::Nudge(Direction::Up)),
            button("⬇️".into(), Pick::Nudge(Direction::Down)),
            button("➡️".into(), Pick::Nudge(Direction::Right)),
        ],
        vec![
            button("➕ Bigger".into(), Pick::Grow),
            button("➖ Smaller".into(), Pick::Shrink),
            button(format!("📏 Step: {}%", picker.step.percent()), Pick::Step),
        ],
        vec![
            button(lock, Pick::Lock),
            button("🎯 Smart".into(), Pick::Smart),
        ],
        vec![
            button("❌ Back".into(), Pick::Back),
            button("🔄 Preview".into(), Pick::Preview),
            button("✅ Use this crop".into(), Pick::Use),
        ],
    ])
}

/// The keyboard under a panel's info, for session `id`.
pub fn info_keyboard(id: i32) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new([[InlineKeyboardButton::callback(
        "📋 Full EXIF",
        Action::Exif.data(id),
    )]])
}

/// The keyboard under a result.
pub fn result_keyboard() -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new([[InlineKeyboardButton::callback(
        "🎛 Keep working on it",
        EDIT_RESULT,
    )]])
}

#[cfg(test)]
mod tests {
    use teloxide::types::InlineKeyboardButtonKind;

    use super::*;
    use crate::modules::media::{image::geometry::Size, session::tests::input};

    fn every_action() -> Vec<Action> {
        let mut actions = vec![
            Action::Rotate,
            Action::Mirror,
            Action::Flip,
            Action::Metadata,
            Action::Reset,
            Action::Apply,
            Action::Close,
            Action::Anchor,
            Action::Trim,
            Action::NoCrop,
            Action::NoResize,
            Action::NoGoal,
            Action::Format(None),
            Action::Ratio(Ratio::new(16, 9).unwrap()),
            Action::Resize(Target::Percent(50)),
            Action::Resize(Target::Longest(1080)),
            Action::Resize(Target::Box {
                size: Size::new(800, 600),
                fill: true,
            }),
            Action::Goal(Goal::Quality(Quality::new(80).unwrap())),
            Action::Goal(Goal::Bytes(500 * 1024)),
        ];
        for view in [
            View::Main,
            View::Crop,
            View::Size,
            View::Format,
            View::Quality,
        ] {
            actions.push(Action::Show(view));
        }
        for slot in [Slot::Steps, Slot::Crop, Slot::Size, Slot::Quality] {
            actions.push(Action::Ask(slot));
        }
        actions.extend(ImageFormat::OUTPUTS.map(|format| Action::Format(Some(format))));
        actions.extend(Pick::ALL.map(Action::Pick));
        actions.extend([Action::Info, Action::Exif]);
        actions
    }

    #[test]
    fn actions_survive_their_callback_data() {
        for action in every_action() {
            let data = action.data(123_456_789);
            assert!(data.len() <= MAX_CALLBACK_DATA, "{data}");
            assert_eq!(Action::parse(&data), Some((123_456_789, action)), "{data}");
        }
        assert_eq!(Action::parse("media:1:zz"), None);
        assert_eq!(Action::parse("trip:1:ok"), None);
        assert_eq!(Action::parse(EDIT_RESULT), None);
    }

    #[test]
    fn buttons_edit_the_recipe_as_steps_would() {
        let mut recipe = Recipe::default();
        let press = |recipe: &mut Recipe, action: Action| action.edit(recipe, false);
        press(&mut recipe, Action::Ratio(Ratio::new(1, 1).unwrap()));
        press(&mut recipe, Action::Anchor);
        press(&mut recipe, Action::Ratio(Ratio::new(4, 5).unwrap()));
        press(&mut recipe, Action::Rotate);
        press(&mut recipe, Action::Resize(Target::Longest(1080)));
        press(&mut recipe, Action::Format(Some(ImageFormat::Webp)));
        press(&mut recipe, Action::Goal(Goal::Bytes(500 * 1024)));
        press(&mut recipe, Action::Metadata);
        assert_eq!(
            recipe.command(),
            "rotate 90 crop 4:5 smart 1080 webp 500kb keep-meta"
        );

        press(&mut recipe, Action::Metadata);
        assert_eq!(recipe.output.keep_metadata, None, "back to the default");
        assert!(!press(&mut recipe, Action::Apply));
        press(&mut recipe, Action::Trim);
        assert!(!press(&mut recipe, Action::Anchor), "trims have no anchor");
        press(&mut recipe, Action::Reset);
        assert!(recipe.is_empty());
    }

    #[test]
    fn typed_answers_set_their_slot() {
        let mut recipe = grammar::parse("webp").unwrap();
        answer(Slot::Crop, "16:9 smart", &mut recipe).unwrap();
        answer(Slot::Size, "800x600 fill", &mut recipe).unwrap();
        answer(Slot::Quality, "70", &mut recipe).unwrap();
        assert_eq!(recipe.command(), "crop 16:9 smart 800x600 fill webp q70");

        answer(Slot::Quality, "2mb", &mut recipe).unwrap();
        assert_eq!(recipe.output.goal, Some(Goal::Bytes(2 * 1024 * 1024)));
        assert!(answer(Slot::Size, "webp", &mut recipe).is_err());
        assert!(answer(Slot::Crop, "sideways", &mut recipe).is_err());
        answer(Slot::Steps, "rotate 180", &mut recipe).unwrap();
        assert_eq!(recipe.command(), "rotate 180");
    }

    #[test]
    fn the_panel_shows_the_steps_and_the_result() {
        let mut state = State::new(input());
        assert_eq!(
            text(&state, false),
            "🖼 <b>IMG_0042.HEIC</b>\nHEIC · 4032×3024 · 2.1 MB\n\n<b>Steps</b>: none yet, pick \
             some below\n<b>Result</b>: JPEG · 4032×3024 · metadata stripped"
        );
        state.recipe = grammar::parse("crop 1:1 1080 webp").unwrap();
        assert!(
            text(&state, true).ends_with(
                "<b>Steps</b>: <code>/img crop 1:1 1080 webp</code>\n<b>Result</b>: WebP · \
                 1080×1080 · metadata kept"
            ),
            "{}",
            text(&state, true)
        );
    }

    #[test]
    fn menus_mark_the_choices() {
        let mut state = State::new(input());
        state.recipe = grammar::parse("crop 16:9 50%").unwrap();
        let labels = |view| -> Vec<String> {
            keyboard(1, &state, view, false)
                .inline_keyboard
                .into_iter()
                .flatten()
                .map(|button| {
                    assert!(matches!(
                        button.kind,
                        InlineKeyboardButtonKind::CallbackData(_)
                    ));
                    button.text
                })
                .collect()
        };
        assert!(labels(View::Main).contains(&"✂️ Crop: 16:9 ▸".to_string()));
        let crop = labels(View::Crop);
        assert!(
            crop.contains(&"• 16:9".to_string())
                && crop.contains(&"🎯 Smart: on what matters".to_string())
        );
        assert!(labels(View::Size).contains(&"• 50%".to_string()));
        assert!(labels(View::Format).contains(&"• Same (JPEG)".to_string()));
    }
}
