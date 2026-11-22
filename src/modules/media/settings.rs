//! `[modules.media]`

use std::{path::PathBuf, time::Duration};

use serde::{Deserialize, Serialize};

use super::{image::recipe::Quality, tool::Program};
use crate::settings::{
    keys::RuntimeSetting,
    kind::{Choices, Kind},
    yes_or_no,
};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct MediaSettings {
    /// How results are written when a recipe doesn't say.
    pub defaults: Defaults,
    /// At most this many files are processed at once; the others wait.
    pub max_concurrent: usize,
    /// The largest image accepted, in pixels (all its frames together):
    /// checked from the header, before the image is decoded.
    pub max_pixels: u64,
    /// How long a program may run, in seconds.
    pub timeout_secs: u64,
    /// Where downloaded files are kept; by default systemd's
    /// `CACHE_DIRECTORY`, else the user's cache directory.
    pub cache_dir: Option<PathBuf>,
    /// How much the cache keeps, in megabytes.
    pub cache_size_mb: u64,
    /// Where the programs are, if not on the `PATH`.
    pub tools: Tools,
}

impl Default for MediaSettings {
    fn default() -> Self {
        Self {
            defaults: Defaults::default(),
            max_concurrent: 2,
            max_pixels: 100_000_000,
            timeout_secs: 60,
            cache_dir: None,
            cache_size_mb: 500,
            tools: Tools::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Defaults {
    pub jpeg_quality: Quality,
    pub webp_quality: Quality,
    pub avif_quality: Quality,
    pub jxl_quality: Quality,
    /// Whether results keep all their metadata (EXIF, GPS, XMP), rather than
    /// only their colour profile.
    #[serde(deserialize_with = "yes_or_no")]
    pub keep_metadata: bool,
}

impl Default for Defaults {
    fn default() -> Self {
        let quality = |value| Quality::new(value).expect("a valid default quality");
        Self {
            jpeg_quality: quality(85),
            webp_quality: quality(80),
            avif_quality: quality(50),
            jxl_quality: quality(75),
            keep_metadata: false,
        }
    }
}

/// The programs' paths, by name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tools {
    pub vips: Option<String>,
    pub vipsheader: Option<String>,
    pub oxipng: Option<String>,
    pub exiftool: Option<String>,
}

impl Tools {
    pub fn vips(&self) -> Program {
        Program::new("vips", self.vips.as_deref())
    }

    pub fn vipsheader(&self) -> Program {
        Program::new("vipsheader", self.vipsheader.as_deref())
    }

    pub fn oxipng(&self) -> Program {
        Program::new("oxipng", self.oxipng.as_deref())
    }

    pub fn exiftool(&self) -> Program {
        Program::new("exiftool", self.exiftool.as_deref())
    }
}

impl MediaSettings {
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_secs.max(1))
    }

    pub fn cache_bytes(&self) -> u64 {
        self.cache_size_mb.saturating_mul(1024 * 1024)
    }

    /// The cache's directory: the configured one, else systemd's
    /// `CACHE_DIRECTORY` (`media` in it), else
    /// `~/.cache/assistant_bot_rs/media`.
    pub fn cache_dir(&self) -> PathBuf {
        if let Some(dir) = &self.cache_dir {
            return dir.clone();
        }
        let env = |name| std::env::var_os(name).filter(|value| !value.is_empty());
        if let Some(dirs) = env("CACHE_DIRECTORY") {
            // systemd lists several with colons; the first is the service's.
            let first = dirs
                .to_string_lossy()
                .split(':')
                .next()
                .unwrap_or_default()
                .to_string();
            return PathBuf::from(first).join("media");
        }
        let base = env("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| env("HOME").map(|home| PathBuf::from(home).join(".cache")))
            .unwrap_or_else(std::env::temp_dir);
        base.join("assistant_bot_rs").join("media")
    }
}

const QUALITY: Kind = Kind::number(1, 100, "", &[50, 60, 70, 75, 80, 85, 90, 95], false);

pub const RUNTIME_SETTINGS: &[RuntimeSetting] = &[
    RuntimeSetting::new(
        "defaults.jpeg_quality",
        "The JPEG quality when a recipe gives none",
    )
    .titled("JPEG quality")
    .kind(QUALITY),
    RuntimeSetting::new(
        "defaults.webp_quality",
        "The WebP quality when a recipe gives none",
    )
    .titled("WebP quality")
    .kind(QUALITY),
    RuntimeSetting::new(
        "defaults.avif_quality",
        "The AVIF quality when a recipe gives none",
    )
    .titled("AVIF quality")
    .kind(QUALITY),
    RuntimeSetting::new(
        "defaults.jxl_quality",
        "The JPEG XL quality when a recipe gives none",
    )
    .titled("JPEG XL quality")
    .kind(QUALITY),
    RuntimeSetting::new(
        "defaults.keep_metadata",
        "Whether results keep their EXIF, GPS and XMP metadata (the colour profile is always kept)",
    )
    .titled("Keep metadata")
    .kind(Kind::one_of(
        Choices::fixed(crate::settings::YES_OR_NO),
        false,
        false,
    )),
    RuntimeSetting::new(
        "max_concurrent",
        "At most this many files are processed at once",
    )
    .titled("Files at once")
    .kind(Kind::number(1, 16, "", &[1, 2, 4], false)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_parse_from_the_file_and_the_panel() {
        let settings: MediaSettings = serde_json::from_value(serde_json::json!({
            "defaults": { "webp_quality": 70, "keep_metadata": "true" },
            "tools": { "vips": "/opt/vips/bin/vips" },
        }))
        .unwrap();
        assert_eq!(settings.defaults.webp_quality.get(), 70);
        assert!(settings.defaults.keep_metadata);
        assert_eq!(settings.tools.vips().path, "/opt/vips/bin/vips");
        assert_eq!(settings.tools.oxipng().path, "oxipng");

        for invalid in [
            serde_json::json!({ "defaults": { "jpeg_quality": 0 } }),
            serde_json::json!({ "tools": { "magick": "x" } }),
        ] {
            assert!(serde_json::from_value::<MediaSettings>(invalid).is_err());
        }
    }

    #[test]
    fn the_cache_has_a_directory() {
        let settings = MediaSettings {
            cache_dir: Some("/var/cache/bot".into()),
            ..MediaSettings::default()
        };
        assert_eq!(settings.cache_dir(), PathBuf::from("/var/cache/bot"));
        assert!(MediaSettings::default().cache_dir().ends_with("media"));
    }
}
