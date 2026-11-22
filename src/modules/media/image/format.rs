//! Image formats: recognized from their bytes, never from a file's name or
//! MIME type, and loaded with their own libvips loader.

use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    Jpeg,
    Png,
    Webp,
    Gif,
    Avif,
    Heic,
    Jxl,
    Tiff,
    Svg,
}

impl ImageFormat {
    /// The formats images can be converted to, as offered.
    pub const OUTPUTS: [Self; 6] = [
        Self::Jpeg,
        Self::Png,
        Self::Webp,
        Self::Avif,
        Self::Jxl,
        Self::Gif,
    ];

    /// The format of a file starting with `bytes` (its first few KB), if it
    /// is one of ours.
    pub fn sniff(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
            return Some(Self::Jpeg);
        }
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Some(Self::Png);
        }
        if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            return Some(Self::Gif);
        }
        if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            return Some(Self::Webp);
        }
        if bytes.starts_with(&[0xFF, 0x0A]) || bytes.starts_with(b"\0\0\0\x0cJXL \r\n\x87\n") {
            return Some(Self::Jxl);
        }
        if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
            return Some(Self::Tiff);
        }
        if let Some(format) = heif(bytes) {
            return Some(format);
        }
        is_svg(bytes).then_some(Self::Svg)
    }

    /// The name people know it by.
    pub fn name(self) -> &'static str {
        match self {
            Self::Jpeg => "JPEG",
            Self::Png => "PNG",
            Self::Webp => "WebP",
            Self::Gif => "GIF",
            Self::Avif => "AVIF",
            Self::Heic => "HEIC",
            Self::Jxl => "JPEG XL",
            Self::Tiff => "TIFF",
            Self::Svg => "SVG",
        }
    }

    /// The word for it in `/img` commands.
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Gif => "gif",
            Self::Avif => "avif",
            Self::Heic => "heic",
            Self::Jxl => "jxl",
            Self::Tiff => "tiff",
            Self::Svg => "svg",
        }
    }

    /// The format a `/img` word names, among the outputs.
    pub fn from_keyword(word: &str) -> Option<Self> {
        let format = match word {
            "jpeg" => Self::Jpeg,
            _ => Self::OUTPUTS
                .into_iter()
                .find(|format| format.keyword() == word)?,
        };
        Some(format)
    }

    pub fn extension(self) -> &'static str {
        self.keyword()
    }

    pub fn mime(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
            Self::Avif => "image/avif",
            Self::Heic => "image/heic",
            Self::Jxl => "image/jxl",
            Self::Tiff => "image/tiff",
            Self::Svg => "image/svg+xml",
        }
    }

    /// The libvips operation that loads it.
    pub fn loader(self) -> &'static str {
        match self {
            Self::Jpeg => "jpegload",
            Self::Png => "pngload",
            Self::Webp => "webpload",
            Self::Gif => "gifload",
            Self::Avif | Self::Heic => "heifload",
            Self::Jxl => "jxlload",
            Self::Tiff => "tiffload",
            Self::Svg => "svgload",
        }
    }

    /// Whether images can be converted to it.
    pub fn is_output(self) -> bool {
        Self::OUTPUTS.contains(&self)
    }

    /// Whether it holds animations that are kept.
    pub fn animates(self) -> bool {
        matches!(self, Self::Gif | Self::Webp)
    }

    /// Whether a quality applies to it. PNG takes one too, as the quality of
    /// a palette.
    pub fn is_lossy(self) -> bool {
        matches!(self, Self::Jpeg | Self::Webp | Self::Avif | Self::Jxl)
    }

    /// The format of the result when none is asked for: the same, unless it
    /// can't be written.
    pub fn default_output(self) -> Self {
        match self {
            Self::Heic => Self::Jpeg,
            Self::Tiff | Self::Svg => Self::Png,
            format => format,
        }
    }
}

impl fmt::Display for ImageFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// HEIF files (HEIC and AVIF) are ISO media files: an `ftyp` box with a major
/// brand and compatible brands.
fn heif(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.get(4..8)? != b"ftyp" {
        return None;
    }
    let length = u32::from_be_bytes(bytes[..4].try_into().ok()?) as usize;
    let end = length.min(bytes.len());
    let major: &[u8; 4] = bytes.get(8..12)?.try_into().ok()?;
    let (compatible, _) = bytes.get(16..end)?.as_chunks::<4>();
    let brands: Vec<&[u8; 4]> = std::iter::once(major).chain(compatible).collect();
    if brands
        .iter()
        .any(|brand| matches!(*brand, b"avif" | b"avis"))
    {
        return Some(ImageFormat::Avif);
    }
    brands
        .iter()
        .any(|brand| {
            matches!(
                *brand,
                b"heic" | b"heix" | b"hevc" | b"hevx" | b"heim" | b"heis" | b"mif1" | b"msf1"
            )
        })
        .then_some(ImageFormat::Heic)
}

/// An SVG document: XML whose start mentions `<svg`.
fn is_svg(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(4096)];
    let text = match std::str::from_utf8(head) {
        Ok(text) => text,
        // Cut in the middle of a character.
        Err(error) => std::str::from_utf8(&head[..error.valid_up_to()]).unwrap_or_default(),
    };
    let text = text.trim_start_matches('\u{feff}').trim_start();
    (text.starts_with("<?xml") || text.starts_with("<svg") || text.starts_with("<!--"))
        && text.contains("<svg")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_are_sniffed_from_their_bytes() {
        let cases: &[(&[u8], ImageFormat)] = &[
            (b"\xFF\xD8\xFF\xE0\0\x10JFIF", ImageFormat::Jpeg),
            (b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", ImageFormat::Png),
            (b"GIF89a\x01\0", ImageFormat::Gif),
            (b"RIFF\x24\0\0\0WEBPVP8 ", ImageFormat::Webp),
            (b"\0\0\0\x1cftypavif\0\0\0\0avifmif1miaf", ImageFormat::Avif),
            (b"\0\0\0\x18ftypheic\0\0\0\0mif1heic", ImageFormat::Heic),
            (b"\0\0\0\x18ftypmif1\0\0\0\0mif1avif", ImageFormat::Avif),
            (b"\xFF\x0A\xFA\x7F", ImageFormat::Jxl),
            (b"II*\0\x08\0\0\0", ImageFormat::Tiff),
            (
                b"\xEF\xBB\xBF<?xml version=\"1.0\"?>\n<svg xmlns=\"\">",
                ImageFormat::Svg,
            ),
            (b"  <svg width=\"10\">", ImageFormat::Svg),
        ];
        for (bytes, format) in cases {
            assert_eq!(ImageFormat::sniff(bytes), Some(*format), "{bytes:?}");
        }
    }

    #[test]
    fn other_files_are_not_images() {
        let cases: &[&[u8]] = &[
            b"",
            b"%PDF-1.7",
            b"<?xml version=\"1.0\"?><html>",
            b"\0\0\0\x18ftypisom\0\0\0\0isomiso2",
            b"RIFF\x24\0\0\0WAVEfmt ",
        ];
        for bytes in cases {
            assert_eq!(ImageFormat::sniff(bytes), None, "{bytes:?}");
        }
    }

    #[test]
    fn keywords_name_the_outputs() {
        for format in ImageFormat::OUTPUTS {
            assert_eq!(ImageFormat::from_keyword(format.keyword()), Some(format));
        }
        assert_eq!(ImageFormat::from_keyword("jpeg"), Some(ImageFormat::Jpeg));
        assert_eq!(ImageFormat::from_keyword("heic"), None);
        assert_eq!(ImageFormat::Heic.default_output(), ImageFormat::Jpeg);
    }
}
