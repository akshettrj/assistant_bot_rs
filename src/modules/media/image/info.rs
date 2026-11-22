//! What an image is, as `/img info` and ℹ️ tell it: its format and size from
//! the probe, and a summary of its metadata (camera, exposure, date, place);
//! and every tag, as `/img exif` and 📋 list them.

use teloxide::utils::html::{bold, escape, link};

use super::{engine::Probe, panel::human_bytes};
use crate::modules::media::metadata::Metadata;

/// The most a listing takes as a message (Telegram's limit is 4096
/// characters); longer ones are sent as a file.
const MAX_MESSAGE: usize = 3800;

/// A full listing of the metadata, as it is sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listing {
    /// In an expandable quote, as HTML.
    Message(String),
    /// As a text file, too long for a message.
    File(String),
}

/// The summary of an image. `metadata` is `None` without exiftool.
pub fn info_text(
    name: Option<&str>,
    probe: &Probe,
    metadata: Option<&Metadata>,
    compressed: bool,
) -> String {
    let title = name.map_or_else(|| bold("Image"), |name| bold(&escape(name)));
    let frames = if probe.is_animated() {
        format!(" · {} frames", probe.frames)
    } else {
        String::new()
    };
    let mut lines = vec![
        format!("ℹ️ {title}"),
        format!(
            "{} · {} · {}{frames}",
            probe.format,
            probe.size,
            human_bytes(probe.bytes)
        ),
    ];

    let profile = metadata.and_then(|metadata| metadata.get("ProfileDescription"));
    lines.push(match (profile, probe.has_icc) {
        (Some(profile), _) => format!("🎨 Colour profile: {}", escape(profile)),
        (None, true) => "🎨 It has a colour profile".to_string(),
        (None, false) => "🎨 No colour profile: sRGB is assumed".to_string(),
    });

    let Some(metadata) = metadata else {
        lines.push(
            "🏷 exiftool isn't installed, so this is all: see modules.media.tools.exiftool"
                .to_string(),
        );
        return finish(lines, compressed);
    };
    if let Some(camera) = camera(metadata) {
        lines.push(format!("📷 {}", escape(&camera)));
    }
    if let Some(exposure) = exposure(metadata) {
        lines.push(format!("⚙️ {}", escape(&exposure)));
    }
    if let Some(date) = metadata
        .get("DateTimeOriginal")
        .or_else(|| metadata.get("CreateDate"))
    {
        lines.push(format!("🕒 {}", escape(&date_text(date))));
    }
    if let Some((latitude, longitude)) = metadata.position() {
        let map = format!(
            "https://www.openstreetmap.org/?mlat={latitude}&mlon={longitude}#map=16/{latitude}/{longitude}"
        );
        lines.push(format!(
            "📍 {latitude}, {longitude} · {}: results leave it out unless keep-meta",
            link(&map, "map")
        ));
    }

    let count = metadata.stored().count();
    lines.push(if count == 0 {
        "🏷 No metadata".to_string()
    } else {
        format!(
            "🏷 {count} tags in {}",
            escape(&metadata.groups().join(", "))
        )
    });
    finish(lines, compressed)
}

fn finish(mut lines: Vec<String>, compressed: bool) -> String {
    if compressed {
        lines.push(
            "ℹ️ Telegram compressed this photo, and dropped its metadata: send it as a file to \
             see the original's."
                .to_string(),
        );
    }
    lines.join("\n")
}

/// `Acme Cam 1 · Acme 35mm f/1.8`, the make left out when the model says it.
fn camera(metadata: &Metadata) -> Option<String> {
    let make = metadata.get("Make").map(str::trim);
    let model = metadata.get("Model").map(str::trim);
    let body = match (make, model) {
        (Some(make), Some(model)) if model.to_lowercase().starts_with(&make.to_lowercase()) => {
            Some(model.to_string())
        }
        (Some(make), Some(model)) => Some(format!("{make} {model}")),
        (make, model) => make.or(model).map(str::to_string),
    };
    let lens = metadata
        .get("LensModel")
        .or_else(|| metadata.get("LensID"))
        .map(str::trim);
    match (body, lens) {
        (Some(body), Some(lens)) => Some(format!("{body} · {lens}")),
        (body, lens) => body.or(lens.map(str::to_string)),
    }
}

/// `1/250 s · f/2.8 · ISO 200 · 35.0 mm`.
fn exposure(metadata: &Metadata) -> Option<String> {
    let parts: Vec<String> = [
        metadata.get("ExposureTime").map(|time| format!("{time} s")),
        metadata.get("FNumber").map(|number| format!("f/{number}")),
        metadata.get("ISO").map(|iso| format!("ISO {iso}")),
        metadata.get("FocalLength").map(str::to_string),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// EXIF's `2026:11:20 18:42:11` as `2026-11-20 18:42:11`.
fn date_text(date: &str) -> String {
    match date.split_once(' ') {
        Some((day, time)) => format!("{} {time}", day.replace(':', "-")),
        None => date.replace(':', "-"),
    }
}

/// Every tag, by group, for the file `name`.
pub fn listing(name: Option<&str>, metadata: &Metadata) -> Listing {
    let title = format!("📋 Metadata of {}", name.unwrap_or("the image"));
    let text = metadata.listing();
    if text.is_empty() {
        return Listing::Message(format!("{}\nThere is none.", escape(&title)));
    }
    if title.chars().count() + text.chars().count() > MAX_MESSAGE {
        return Listing::File(format!("{title}\n\n{text}"));
    }
    Listing::Message(format!(
        "{}\n<blockquote expandable>{}</blockquote>",
        bold(&escape(&title)),
        escape(text.trim_end())
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::media::{
        image::{format::ImageFormat, geometry::Size},
        metadata::tests::PHOTO,
    };

    fn probe() -> Probe {
        Probe {
            format: ImageFormat::Jpeg,
            size: Size::new(6000, 4000),
            frames: 1,
            has_icc: false,
            has_exif: true,
            bytes: 8 * 1024 * 1024,
        }
    }

    #[test]
    fn info_sums_up_the_camera_exposure_date_and_place() {
        let metadata = Metadata::parse(PHOTO).unwrap();
        let text = info_text(Some("DSC_0042.JPG"), &probe(), Some(&metadata), false);
        assert_eq!(
            text,
            "ℹ️ <b>DSC_0042.JPG</b>\nJPEG · 6000×4000 · 8.0 MB\n🎨 No colour profile: sRGB is \
             assumed\n📷 Acme Cam 1 · Acme 35mm f/1.8\n⚙️ 1/250 s · f/2.8 · ISO 200 · 35.0 \
             mm\n🕒 2026-11-20 18:42:11\n📍 12.970095, 77.594563 · <a \
             href=\"https://www.openstreetmap.org/?mlat=12.970095&amp;mlon=77.594563#map=16/12.970095/77.594563\">map</a>: \
             results leave it out unless keep-meta\n🏷 11 tags in IFD0, ExifIFD, GPS, XMP-dc"
        );
    }

    #[test]
    fn info_without_exiftool_says_so() {
        let text = info_text(None, &probe(), None, true);
        assert!(text.contains("exiftool isn't installed"), "{text}");
        assert!(text.ends_with("to see the original's."), "{text}");
    }

    #[test]
    fn makes_are_not_repeated() {
        let metadata =
            Metadata::parse(r#"[{"IFD0:Make": "Apple", "IFD0:Model": "Apple iPhone 15 Pro"}]"#)
                .unwrap();
        assert_eq!(camera(&metadata).as_deref(), Some("Apple iPhone 15 Pro"));
    }

    #[test]
    fn long_listings_become_files() {
        let metadata = Metadata::parse(PHOTO).unwrap();
        let Listing::Message(message) = listing(Some("a.jpg"), &metadata) else {
            panic!("a short listing is a message");
        };
        assert!(message.starts_with("<b>📋 Metadata of a.jpg</b>\n<blockquote expandable>[IFD0]"));

        let many: Vec<String> = (0..400)
            .map(|index| format!("\"XMP-x:Tag{index}\": \"a long enough value\""))
            .collect();
        let metadata = Metadata::parse(&format!("[{{{}}}]", many.join(","))).unwrap();
        assert!(
            matches!(listing(None, &metadata), Listing::File(text) if text.starts_with("📋 Metadata of the image\n\n[XMP-x]"))
        );
    }
}
