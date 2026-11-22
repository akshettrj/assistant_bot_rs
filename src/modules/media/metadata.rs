//! A file's metadata (EXIF, XMP, IPTC, ICC, …), read by exiftool, which
//! knows images, and later PDFs and audio, alike. Tags keep exiftool's order
//! and are named by their group: `IFD0:Make`, `GPS:GPSLatitude`.

use std::path::Path;

use super::tool::{Program, Sandbox, ToolError};

/// The groups left out: the file system's details (paths, permissions,
/// dates of the cached copy) and exiftool's own.
const LEFT_OUT: [&str; 3] = ["--System:all", "--ExifTool:all", "--File:all"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    pub group: String,
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metadata {
    pub tags: Vec<Tag>,
}

/// Reads the metadata of the file at `input` with `exiftool`.
pub async fn read(
    sandbox: &Sandbox<'_>,
    exiftool: &Program,
    input: &Path,
) -> Result<Metadata, ToolError> {
    let mut args: Vec<std::ffi::OsString> = ["-json", "-groupNames1", "-coordFormat", "%+.6f"]
        .into_iter()
        .chain(LEFT_OUT)
        .map(Into::into)
        .collect();
    args.push(input.into());
    let json = sandbox.run(exiftool, args).await?;
    Metadata::parse(&json).map_err(|reason| ToolError::Failed(exiftool.name, reason))
}

impl Metadata {
    /// exiftool's `-json -groupNames1` output, for one file.
    pub fn parse(json: &str) -> Result<Self, String> {
        let files: Vec<serde_json::Map<String, serde_json::Value>> =
            serde_json::from_str(json).map_err(|error| format!("unexpected output: {error}"))?;
        let file = files.into_iter().next().unwrap_or_default();
        let tags = file
            .into_iter()
            .filter_map(|(key, value)| {
                let (group, name) = key.split_once(':')?;
                Some(Tag {
                    group: group.to_string(),
                    name: name.to_string(),
                    value: text(value),
                })
            })
            .collect();
        Ok(Self { tags })
    }

    /// The first tag called `name`, in any group.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|tag| tag.name == name)
            .map(|tag| tag.value.as_str())
    }

    /// The groups, in order, without exiftool's computed `Composite` one.
    pub fn groups(&self) -> Vec<&str> {
        let mut groups: Vec<&str> = Vec::new();
        for tag in &self.tags {
            if tag.group != "Composite" && !groups.contains(&tag.group.as_str()) {
                groups.push(&tag.group);
            }
        }
        groups
    }

    /// The tags read from the file, the computed ones left out.
    pub fn stored(&self) -> impl Iterator<Item = &Tag> {
        self.tags.iter().filter(|tag| tag.group != "Composite")
    }

    /// Where it was taken, as signed decimal degrees.
    pub fn position(&self) -> Option<(f64, f64)> {
        let (latitude, longitude) = self.get("GPSPosition")?.split_once(',')?;
        Some((
            latitude.trim().parse().ok()?,
            longitude.trim().parse().ok()?,
        ))
    }

    /// Every tag read from the file, by group:
    ///
    /// ```text
    /// [IFD0]
    /// Make: Acme
    /// ```
    pub fn listing(&self) -> String {
        let mut text = String::new();
        let mut group = None;
        for tag in self.stored() {
            if group != Some(&tag.group) {
                if group.is_some() {
                    text.push('\n');
                }
                text.push_str(&format!("[{}]\n", tag.group));
                group = Some(&tag.group);
            }
            text.push_str(&format!("{}: {}\n", tag.name, tag.value));
        }
        text
    }
}

/// A tag's value as text.
fn text(value: serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text,
        serde_json::Value::Array(values) => {
            values.into_iter().map(text).collect::<Vec<_>>().join(", ")
        }
        value => value.to_string(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// What exiftool prints for a photo with a camera, a lens and a place.
    pub(crate) const PHOTO: &str = r#"[{
      "SourceFile": "t.jpg",
      "IFD0:Make": "Acme",
      "IFD0:Model": "Cam 1",
      "ExifIFD:ExposureTime": "1/250",
      "ExifIFD:FNumber": 2.8,
      "ExifIFD:ISO": 200,
      "ExifIFD:DateTimeOriginal": "2026:11:20 18:42:11",
      "ExifIFD:FocalLength": "35.0 mm",
      "ExifIFD:LensModel": "Acme 35mm f/1.8",
      "GPS:GPSLatitude": 12.970095,
      "GPS:GPSLongitude": 77.594563,
      "XMP-dc:Subject": ["sea", "sky"],
      "Composite:GPSPosition": "+12.970095, +77.594563"
    }]"#;

    #[test]
    fn tags_keep_their_group_and_order() {
        let metadata = Metadata::parse(PHOTO).unwrap();
        assert_eq!(metadata.get("FNumber"), Some("2.8"));
        assert_eq!(metadata.get("Subject"), Some("sea, sky"));
        assert_eq!(metadata.get("SourceFile"), None, "not a tag");
        assert_eq!(metadata.groups(), ["IFD0", "ExifIFD", "GPS", "XMP-dc"]);
        assert_eq!(metadata.position(), Some((12.970095, 77.594563)));
    }

    #[test]
    fn listings_go_group_by_group() {
        let metadata = Metadata::parse(PHOTO).unwrap();
        let listing = metadata.listing();
        assert!(
            listing.starts_with(
                "[IFD0]\nMake: Acme\nModel: Cam 1\n\n[ExifIFD]\nExposureTime: 1/250\n"
            ),
            "{listing}"
        );
        assert!(!listing.contains("Composite"));
    }

    /// Against the real exiftool, skipped when it isn't on the `PATH`.
    #[tokio::test]
    async fn exiftool_reads_tags_but_not_the_file_system() {
        use std::process::Command;
        let found = |program: &str| Command::new(program).arg("-ver").output().is_ok();
        if !found("exiftool") || Command::new("vips").arg("--version").output().is_err() {
            eprintln!("skipped: exiftool or vips isn't on the PATH");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("photo.jpg");
        let run = |program: &str, args: &[&str]| {
            let status = Command::new(program)
                .args(args)
                .current_dir(dir.path())
                .status()
                .unwrap();
            assert!(status.success(), "{program} {args:?}");
        };
        run("vips", &["black", "photo.jpg", "64", "48", "--bands", "3"]);
        run(
            "exiftool",
            &[
                "-q",
                "-overwrite_original",
                "-Make=Acme",
                "-GPSLatitude=12.5",
                "-GPSLatitudeRef=S",
                "-GPSLongitude=77.25",
                "-GPSLongitudeRef=E",
                "photo.jpg",
            ],
        );

        let work = tempfile::tempdir().unwrap();
        let sandbox = Sandbox {
            dir: work.path(),
            timeout: std::time::Duration::from_secs(30),
        };
        let metadata = read(&sandbox, &Program::new("exiftool", None), &photo)
            .await
            .unwrap();
        assert_eq!(metadata.get("Make"), Some("Acme"));
        assert_eq!(metadata.position(), Some((-12.5, 77.25)));
        assert!(
            metadata
                .tags
                .iter()
                .all(|tag| !["System", "File", "ExifTool"].contains(&tag.group.as_str())),
            "{:?}",
            metadata.groups()
        );
    }

    #[test]
    fn files_without_metadata_have_no_tags() {
        let metadata = Metadata::parse(r#"[{"SourceFile": "t.png"}]"#).unwrap();
        assert!(metadata.tags.is_empty() && metadata.position().is_none());
        assert!(Metadata::parse("not json").is_err());
    }
}
