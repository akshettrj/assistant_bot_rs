//! The image engine: what an image is ([`ImageEngine::probe`]) and its
//! recipe rendered ([`ImageEngine::render`]). [`Vips`] does it with the
//! libvips command line; the geometry is worked out in Rust beforehand
//! ([`super::geometry`], [`super::recipe`]), so libvips only applies exact
//! pixel operations.
//!
//! Every step writes libvips' own uncompressed `.v` format, so the only
//! lossy step is the final encode. An animation is split into its frames,
//! each frame gets the same steps, and the frames are joined again (which
//! keeps the frames' delays and the loop count).

use std::{
    fmt, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

use super::{
    format::ImageFormat,
    geometry::{Point, Rect, Size, scaling},
    recipe::{CropError, Found, Goal, Lookup, Quality, Recipe, Rotation},
    search,
};
use crate::modules::media::{
    settings::{Defaults, Tools},
    tool::{Program, Sandbox, ToolError},
};

/// What an image is, from its header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Probe {
    pub format: ImageFormat,
    /// Its size as shown, with its EXIF orientation applied (a frame's, for
    /// an animation).
    pub size: Size,
    /// Its frames, or pages: 1 for most images.
    pub frames: u32,
    pub has_icc: bool,
    pub has_exif: bool,
    /// The size of the file.
    pub bytes: u64,
}

impl Probe {
    pub fn is_animated(&self) -> bool {
        self.frames > 1 && self.format.animates()
    }

    /// The pixels that decoding it makes, every frame of an animation
    /// included.
    pub fn pixels(&self) -> u64 {
        let frames = if self.is_animated() { self.frames } else { 1 };
        self.size.pixels() * u64::from(frames)
    }
}

/// An image to render.
#[derive(Clone, Copy, Debug)]
pub struct Render<'a> {
    pub input: &'a Path,
    pub probe: &'a Probe,
    pub recipe: &'a Recipe,
    pub defaults: &'a Defaults,
}

/// A rendered image, in the job's directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rendered {
    pub path: PathBuf,
    pub format: ImageFormat,
    pub size: Size,
    pub frames: u32,
    /// The quality it was encoded with, for the formats that take one.
    pub quality: Option<Quality>,
    pub bytes: u64,
    pub notes: Vec<Note>,
}

/// Something about a result worth saying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Note {
    /// The output format can't animate.
    FirstFrameOnly,
    /// Even the smallest level is over the target size.
    TargetMissed { target: u64 },
    /// The format takes no quality.
    QualityIgnored(ImageFormat),
    /// The image is already smaller than the resize asks, and wasn't
    /// enlarged.
    NotEnlarged,
}

impl fmt::Display for Note {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FirstFrameOnly => {
                f.write_str("only the first frame is kept: use GIF or WebP to keep the animation")
            }
            Self::TargetMissed { target } => write!(
                f,
                "even the lowest quality is over {}: resize it too, e.g. add 50%",
                super::recipe::bytes_text(*target)
            ),
            Self::QualityIgnored(format) => write!(f, "{format} takes no quality"),
            Self::NotEnlarged => {
                f.write_str("it is already smaller than that: add `up` to enlarge it")
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ImageError {
    #[error(transparent)]
    Tool(#[from] ToolError),
    #[error(transparent)]
    Crop(#[from] CropError),
    #[error("{0} can't be compressed to a size: pick another format, e.g. webp")]
    NoTargetSize(ImageFormat),
    #[error("libvips said something unexpected: {0}")]
    Unexpected(String),
    #[error("couldn't work on the files: {0}")]
    Io(#[from] io::Error),
}

/// Where an engine works: the sandbox its programs run in, and which programs.
#[derive(Clone, Copy, Debug)]
pub struct Workshop<'a> {
    pub sandbox: Sandbox<'a>,
    pub tools: &'a Tools,
}

pub trait ImageEngine: Send + Sync + fmt::Debug {
    /// What the image at `input`, recognized as `format`, is.
    fn probe<'a>(
        &'a self,
        workshop: Workshop<'a>,
        input: &'a Path,
        format: ImageFormat,
    ) -> BoxFuture<'a, Result<Probe, ImageError>>;

    /// The image rendered with its recipe, in the sandbox's directory.
    fn render<'a>(
        &'a self,
        workshop: Workshop<'a>,
        job: Render<'a>,
    ) -> BoxFuture<'a, Result<Rendered, ImageError>>;
}

/// The libvips command line, with oxipng for PNGs when it is there.
#[derive(Clone, Copy, Debug, Default)]
pub struct Vips;

impl ImageEngine for Vips {
    fn probe<'a>(
        &'a self,
        workshop: Workshop<'a>,
        input: &'a Path,
        format: ImageFormat,
    ) -> BoxFuture<'a, Result<Probe, ImageError>> {
        Box::pin(async move {
            let header = workshop
                .sandbox
                .run(
                    &workshop.tools.vipsheader(),
                    [OsArg::from("-a"), input.into()],
                )
                .await?;
            let bytes = tokio::fs::metadata(input).await?.len();
            parse_header(&header, format, bytes)
        })
    }

    fn render<'a>(
        &'a self,
        workshop: Workshop<'a>,
        job: Render<'a>,
    ) -> BoxFuture<'a, Result<Rendered, ImageError>> {
        Box::pin(async move { Renderer::new(workshop).render(job).await })
    }
}

type OsArg = std::ffi::OsString;

/// The fields of `vipsheader -a`.
fn parse_header(header: &str, format: ImageFormat, bytes: u64) -> Result<Probe, ImageError> {
    let field = |name: &str| {
        header.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key.trim() == name).then(|| value.trim())
        })
    };
    let number = |name: &str| -> Result<u32, ImageError> {
        field(name)
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| ImageError::Unexpected(format!("no {name} in the header")))
    };
    let size = Size::new(number("width")?, number("height")?);
    let orientation = number("orientation").unwrap_or(1);
    Ok(Probe {
        format,
        // Orientations 5 to 8 turn the image a quarter.
        size: if (5..=8).contains(&orientation) {
            size.transposed()
        } else {
            size
        },
        frames: number("n-pages").unwrap_or(1).max(1),
        has_icc: field("icc-profile-data").is_some(),
        has_exif: field("exif-data").is_some(),
        bytes,
    })
}

/// One render: the steps, applied to every frame.
struct Renderer<'a> {
    workshop: Workshop<'a>,
    vips: Program,
    /// The files made so far, to name the next ones.
    made: AtomicUsize,
}

impl<'a> Renderer<'a> {
    fn new(workshop: Workshop<'a>) -> Self {
        Self {
            workshop,
            vips: workshop.tools.vips(),
            made: AtomicUsize::new(0),
        }
    }

    fn dir(&self) -> &Path {
        self.workshop.sandbox.dir
    }

    /// A new file in the job's directory.
    fn file(&self, extension: &str) -> PathBuf {
        let number = self.made.fetch_add(1, Ordering::Relaxed) + 1;
        self.dir().join(format!("{number}.{extension}"))
    }

    async fn vips<I, S>(&self, args: I) -> Result<String, ToolError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        self.workshop.sandbox.run(&self.vips, args).await
    }

    /// Applies `operation` with `args` to every frame, replacing them.
    async fn each(
        &self,
        frames: &mut [PathBuf],
        operation: &str,
        args: &[String],
    ) -> Result<(), ImageError> {
        for frame in frames.iter_mut() {
            let out = self.file("v");
            let mut command: Vec<OsArg> = vec![operation.into(), (&*frame).into(), (&out).into()];
            command.extend(args.iter().map(OsArg::from));
            self.vips(command).await?;
            tokio::fs::remove_file(&frame).await?;
            *frame = out;
        }
        Ok(())
    }

    async fn render(self, job: Render<'_>) -> Result<Rendered, ImageError> {
        let probe = job.probe;
        let recipe = job.recipe;
        let format = recipe
            .output
            .format
            .unwrap_or_else(|| probe.format.default_output());
        let animated = probe.is_animated() && format.animates();
        let mut notes = Vec::new();
        if probe.is_animated() && !format.animates() {
            notes.push(Note::FirstFrameOnly);
        }

        let mut frames = self.load(job.input, probe, animated).await?;
        let mut size = probe.size;

        if recipe.rotate != Rotation::None {
            let angle = format!("d{}", recipe.rotate.degrees());
            self.each(&mut frames, "rot", &[angle]).await?;
            size = recipe.rotate.apply(size);
        }
        for (flip, direction) in [
            (recipe.flip.horizontal, "horizontal"),
            (recipe.flip.vertical, "vertical"),
        ] {
            if flip {
                self.each(&mut frames, "flip", &[direction.to_string()])
                    .await?;
            }
        }

        if let Some(crop) = recipe.crop {
            let found = match crop.lookup(size) {
                Some(Lookup::Attention(part)) => {
                    Some(Found::Attention(self.attention(&frames[0], part).await?))
                }
                Some(Lookup::Trim) => Some(Found::Trim(self.trim(&frames[0]).await?)),
                None => None,
            };
            let rect = crop.rect(size, found)?;
            if !rect.is_whole(size) {
                self.extract(&mut frames, rect).await?;
                size = rect.size();
            }
        }

        if let Some(resize) = recipe.resize {
            match scaling(size, resize.target, resize.enlarge) {
                Some(scaling) => {
                    let scale =
                        |to: u32, from: u32| format!("{:.12}", f64::from(to) / f64::from(from));
                    let args = [
                        scale(scaling.to.width, size.width),
                        "--vscale".to_string(),
                        scale(scaling.to.height, size.height),
                    ];
                    self.each(&mut frames, "resize", &args).await?;
                    if let Some(cut) = scaling.then {
                        self.extract(&mut frames, cut).await?;
                    }
                    size = scaling.result();
                }
                None => notes.push(Note::NotEnlarged),
            }
        }

        let image = if animated {
            let joined = self.file("v");
            let list = frames
                .iter()
                .map(|frame| frame.to_string_lossy())
                .collect::<Vec<_>>()
                .join(" ");
            self.vips([
                OsArg::from("arrayjoin"),
                list.into(),
                (&joined).into(),
                "--across".into(),
                "1".into(),
            ])
            .await?;
            joined
        } else {
            frames.remove(0)
        };

        let keep = recipe
            .output
            .keep_metadata
            .unwrap_or(job.defaults.keep_metadata);
        let page_height = animated.then_some(size.height);
        let encoder = Encoder {
            image: &image,
            format,
            keep,
            page_height,
        };
        let (path, quality) = match recipe.output.goal {
            Some(Goal::Bytes(target)) => {
                let (path, quality, fits) = self.compress(&encoder, target).await?;
                if !fits {
                    notes.push(Note::TargetMissed { target });
                }
                (path, quality)
            }
            Some(Goal::Quality(quality)) => {
                if format.is_lossy() || format == ImageFormat::Png {
                    (self.encode(&encoder, Some(quality)).await?, Some(quality))
                } else {
                    notes.push(Note::QualityIgnored(format));
                    (self.encode(&encoder, None).await?, None)
                }
            }
            None => {
                let quality = default_quality(format, job.defaults);
                (self.encode(&encoder, quality).await?, quality)
            }
        };

        let bytes = tokio::fs::metadata(&path).await?.len();
        Ok(Rendered {
            path,
            format,
            size,
            frames: if animated { probe.frames } else { 1 },
            quality,
            bytes,
            notes,
        })
    }

    /// The image's frames, loaded with its own loader (so that no other
    /// loader, e.g. ImageMagick's, ever reads the file), oriented.
    async fn load(
        &self,
        input: &Path,
        probe: &Probe,
        animated: bool,
    ) -> Result<Vec<PathBuf>, ImageError> {
        let loaded = self.file("v");
        let mut args: Vec<OsArg> =
            vec![probe.format.loader().into(), input.into(), (&loaded).into()];
        if animated {
            args.extend(["--n".into(), "-1".into()]);
        }
        self.vips(args).await?;

        if !animated {
            let oriented = self.file("v");
            self.vips([OsArg::from("autorot"), (&loaded).into(), (&oriented).into()])
                .await?;
            tokio::fs::remove_file(&loaded).await?;
            return Ok(vec![oriented]);
        }

        // An animation is one tall image, its frames one under the other.
        let frame = probe.size;
        let mut frames = Vec::new();
        for index in 0..probe.frames {
            let out = self.file("v");
            let rect = Rect::new(0, index * frame.height, frame.width, frame.height);
            let mut args = vec![OsArg::from("extract_area"), (&loaded).into(), (&out).into()];
            args.extend(rect_args(rect).into_iter().map(OsArg::from));
            self.vips(args).await?;
            frames.push(out);
        }
        tokio::fs::remove_file(&loaded).await?;
        Ok(frames)
    }

    async fn extract(&self, frames: &mut [PathBuf], rect: Rect) -> Result<(), ImageError> {
        self.each(frames, "extract_area", &rect_args(rect)).await
    }

    /// The centre of attention for a crop of `size`.
    async fn attention(&self, frame: &Path, size: Size) -> Result<Point, ImageError> {
        let scratch = self.file("v");
        let output = self
            .vips([
                OsArg::from("smartcrop"),
                frame.into(),
                (&scratch).into(),
                size.width.to_string().into(),
                size.height.to_string().into(),
                "--interesting".into(),
                "attention".into(),
                "--attention-x".into(),
                "--attention-y".into(),
            ])
            .await?;
        tokio::fs::remove_file(&scratch).await?;
        match numbers(&output)[..] {
            [x, y] => Ok(Point { x, y }),
            _ => Err(ImageError::Unexpected(format!(
                "smartcrop printed {output:?}"
            ))),
        }
    }

    /// The part inside uniform borders, if there is one.
    async fn trim(&self, frame: &Path) -> Result<Option<Rect>, ImageError> {
        // The border's colour is the top left pixel's (`find_trim` would
        // take white).
        let corner = self
            .vips([
                OsArg::from("getpoint"),
                frame.into(),
                "0".into(),
                "0".into(),
            ])
            .await?;
        let output = self
            .vips([
                OsArg::from("find_trim"),
                frame.into(),
                "--background".into(),
                corner.trim().into(),
            ])
            .await?;
        match numbers(&output)[..] {
            [_, _, 0, _] | [_, _, _, 0] => Ok(None),
            [left, top, width, height] => Ok(Some(Rect::new(left, top, width, height))),
            _ => Err(ImageError::Unexpected(format!(
                "find_trim printed {output:?}"
            ))),
        }
    }

    /// The image written as the encoder says, at `quality`.
    async fn encode(
        &self,
        encoder: &Encoder<'_>,
        quality: Option<Quality>,
    ) -> Result<PathBuf, ImageError> {
        let out = self.file(encoder.format.extension());
        self.encode_to(encoder, quality, &out).await?;
        Ok(out)
    }

    async fn encode_to(
        &self,
        encoder: &Encoder<'_>,
        quality: Option<Quality>,
        out: &Path,
    ) -> Result<(), ImageError> {
        self.vips(encoder.args(out, quality)).await?;
        if encoder.format == ImageFormat::Png {
            self.optimize_png(out, encoder.keep).await?;
        }
        Ok(())
    }

    /// The best encode of at most `target` bytes, else the smallest; and
    /// whether it fits.
    async fn compress(
        &self,
        encoder: &Encoder<'_>,
        target: u64,
    ) -> Result<(PathBuf, Option<Quality>, bool), ImageError> {
        let levels = levels(encoder.format)?;
        let at = |level: usize| {
            self.dir()
                .join(format!("level-{level}.{}", encoder.format.extension()))
        };
        let outcome = search::best_fit(levels.len(), target, |level| {
            let (this, levels, path) = (self, &levels, at(level));
            async move {
                this.encode_to(encoder, levels[level], &path).await?;
                Ok::<_, ImageError>(tokio::fs::metadata(&path).await?.len())
            }
        })
        .await?;
        Ok((at(outcome.level), levels[outcome.level], outcome.fits))
    }

    /// Lossless recompression, when oxipng is there.
    async fn optimize_png(&self, path: &Path, keep: bool) -> Result<(), ImageError> {
        let mut args: Vec<OsArg> = vec!["--opt".into(), "2".into(), "--quiet".into()];
        if !keep {
            // Keeps what affects the colours, like the ICC profile.
            args.extend(["--strip".into(), "safe".into()]);
        }
        args.push(path.into());
        let oxipng = self.workshop.tools.oxipng();
        match self.workshop.sandbox.run(&oxipng, args).await {
            Ok(_) => Ok(()),
            Err(error) if error.is_missing() => {
                tracing::debug!(%error, "PNGs are not optimized");
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }
}

/// How the result is written.
struct Encoder<'a> {
    image: &'a Path,
    format: ImageFormat,
    keep: bool,
    /// An animation's frame height.
    page_height: Option<u32>,
}

impl Encoder<'_> {
    fn args(&self, out: &Path, quality: Option<Quality>) -> Vec<OsArg> {
        let saver = match self.format {
            ImageFormat::Jpeg => "jpegsave",
            ImageFormat::Png => "pngsave",
            ImageFormat::Webp => "webpsave",
            ImageFormat::Gif => "gifsave",
            ImageFormat::Avif | ImageFormat::Heic => "heifsave",
            ImageFormat::Jxl => "jxlsave",
            ImageFormat::Tiff => "tiffsave",
            ImageFormat::Svg => unreachable!("SVG is never an output"),
        };
        let mut args: Vec<OsArg> = vec![saver.into(), self.image.into(), out.into()];
        let mut add = |items: &[&str]| args.extend(items.iter().map(OsArg::from));
        let q = quality.map(|quality| quality.get().to_string());
        match (self.format, q.as_deref()) {
            // JPEG has no transparency: it goes white rather than black.
            (ImageFormat::Jpeg, q) => {
                add(&["--optimize-coding", "--background", "255"]);
                if let Some(q) = q {
                    add(&["--Q", q]);
                }
            }
            (ImageFormat::Png, Some(q)) => add(&["--palette", "--Q", q]),
            (ImageFormat::Avif, q) => {
                add(&["--compression", "av1"]);
                if let Some(q) = q {
                    add(&["--Q", q]);
                }
            }
            (ImageFormat::Webp | ImageFormat::Jxl, Some(q)) => add(&["--Q", q]),
            _ => {}
        }
        if !self.keep && self.format != ImageFormat::Gif {
            add(&["--keep", "icc"]);
        }
        if let Some(height) = self.page_height {
            args.extend(["--page-height".into(), height.to_string().into()]);
        }
        args
    }
}

/// The quality a format is encoded with when the recipe gives none.
fn default_quality(format: ImageFormat, defaults: &Defaults) -> Option<Quality> {
    match format {
        ImageFormat::Jpeg => Some(defaults.jpeg_quality),
        ImageFormat::Webp => Some(defaults.webp_quality),
        ImageFormat::Avif => Some(defaults.avif_quality),
        ImageFormat::Jxl => Some(defaults.jxl_quality),
        _ => None,
    }
}

/// A target size's levels, from the best quality to the smallest file.
fn levels(format: ImageFormat) -> Result<Vec<Option<Quality>>, ImageError> {
    if format.is_lossy() {
        return Ok((40..=95).rev().map(Quality::new).collect());
    }
    if format == ImageFormat::Png {
        // Lossless, then palettes of lower and lower quality.
        return Ok([None, Some(90), Some(70), Some(50), Some(30), Some(10)]
            .into_iter()
            .map(|quality| quality.and_then(Quality::new))
            .collect());
    }
    Err(ImageError::NoTargetSize(format))
}

fn rect_args(rect: Rect) -> Vec<String> {
    [rect.left, rect.top, rect.width, rect.height]
        .map(|value| value.to_string())
        .to_vec()
}

/// The numbers printed, one per line.
fn numbers(output: &str) -> Vec<u32> {
    output
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_give_the_shown_size() {
        let header = "x.jpg: 4000x3000 uchar, 3 bands, srgb, jpegload\nwidth: 4000\nheight: \
                      3000\norientation: 6\nexif-data: 23456 bytes of binary data\n";
        let probe = parse_header(header, ImageFormat::Jpeg, 99).unwrap();
        assert_eq!(probe.size, Size::new(3000, 4000));
        assert_eq!(probe.frames, 1);
        assert!(probe.has_exif && !probe.has_icc);

        let gif = "width: 100\nheight: 80\nn-pages: 3\npage-height: 80\n";
        let probe = parse_header(gif, ImageFormat::Gif, 1).unwrap();
        assert!(probe.is_animated());
        assert_eq!(probe.pixels(), 3 * 8000);
        assert!(parse_header("height: 1", ImageFormat::Png, 1).is_err());
    }

    #[test]
    fn encoders_strip_all_but_the_colour_profile() {
        let encoder = Encoder {
            image: Path::new("in.v"),
            format: ImageFormat::Webp,
            keep: false,
            page_height: Some(80),
        };
        let args: Vec<_> = encoder
            .args(Path::new("out.webp"), Quality::new(80))
            .into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect();
        assert_eq!(
            args,
            [
                "webpsave",
                "in.v",
                "out.webp",
                "--Q",
                "80",
                "--keep",
                "icc",
                "--page-height",
                "80"
            ]
        );
    }

    #[test]
    fn target_sizes_search_qualities_or_palettes() {
        let lossy = levels(ImageFormat::Webp).unwrap();
        assert_eq!(lossy.len(), 56);
        assert_eq!(lossy[0], Quality::new(95));
        assert_eq!(levels(ImageFormat::Png).unwrap()[0], None);
        assert!(matches!(
            levels(ImageFormat::Gif),
            Err(ImageError::NoTargetSize(ImageFormat::Gif))
        ));
    }
}

/// Against the real libvips, on images it makes. Skipped when `vips` isn't on
/// the `PATH` (the dev shell and `nix flake check` have it).
#[cfg(test)]
mod with_vips {
    use std::{process::Command, time::Duration};

    use super::*;
    use crate::modules::media::image::grammar::parse;

    fn available() -> bool {
        let found = Command::new("vips").arg("--version").output().is_ok();
        if !found {
            eprintln!("skipped: vips isn't on the PATH");
        }
        found
    }

    /// Runs `vips` in `dir`, for the fixtures.
    fn vips(dir: &Path, args: &[&str]) {
        let status = Command::new("vips")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success(), "vips {args:?}");
    }

    /// A noisy 400×300 colour image, as `name`.
    fn noise(dir: &Path, name: &str) -> PathBuf {
        vips(dir, &["gaussnoise", "grey.v", "400", "300"]);
        vips(dir, &["bandjoin", "grey.v grey.v grey.v", "colour.v"]);
        vips(dir, &["cast", "colour.v", name, "uchar"]);
        dir.join(name)
    }

    /// A 3-frame animated GIF of 100×80.
    fn animation(dir: &Path) -> PathBuf {
        for i in 0..3 {
            let (frame, coloured) = (format!("b{i}.v"), format!("c{i}.v"));
            vips(dir, &["black", &frame, "100", "80", "--bands", "3"]);
            let offset = format!("{} 50 {}", i * 100, 200 - i * 80);
            vips(
                dir,
                &["linear", &frame, &coloured, "1 1 1", &offset, "--uchar"],
            );
        }
        vips(
            dir,
            &["arrayjoin", "c0.v c1.v c2.v", "strip.v", "--across", "1"],
        );
        vips(
            dir,
            &["gifsave", "strip.v", "anim.gif", "--page-height", "80"],
        );
        dir.join("anim.gif")
    }

    async fn render(input: &Path, format: ImageFormat, recipe: &str) -> (Probe, Rendered) {
        let work = tempfile::tempdir().unwrap();
        let tools = Tools::default();
        let workshop = Workshop {
            sandbox: Sandbox {
                dir: work.path(),
                timeout: Duration::from_secs(60),
            },
            tools: &tools,
        };
        let probe = Vips.probe(workshop, input, format).await.unwrap();
        let recipe = parse(recipe).unwrap();
        let rendered = Vips
            .render(
                workshop,
                Render {
                    input,
                    probe: &probe,
                    recipe: &recipe,
                    defaults: &Defaults::default(),
                },
            )
            .await
            .unwrap();
        // Out of the job's directory, which goes with `work`.
        let kept = input.with_extension(format!("out.{}", rendered.format.extension()));
        std::fs::rename(&rendered.path, &kept).unwrap();
        let rendered = Rendered {
            path: kept,
            ..rendered
        };
        (probe, rendered)
    }

    /// The format and size of a written image, as libvips reads it back.
    fn read_back(path: &Path) -> (Option<ImageFormat>, Size) {
        let head = std::fs::read(path).unwrap();
        let header = Command::new("vipsheader")
            .arg("-a")
            .arg(path)
            .output()
            .unwrap();
        let header = String::from_utf8(header.stdout).unwrap();
        let probe = parse_header(&header, ImageFormat::Png, 0).unwrap();
        (ImageFormat::sniff(&head), probe.size)
    }

    #[tokio::test]
    async fn images_are_cropped_resized_and_converted() {
        if !available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let input = noise(dir.path(), "in.jpg");

        let (probe, rendered) =
            render(&input, ImageFormat::Jpeg, "crop 1:1 smart 100 webp q70").await;
        assert_eq!(probe.size, Size::new(400, 300));
        assert_eq!(rendered.size, Size::new(100, 100));
        assert_eq!(rendered.quality, Quality::new(70));
        assert_eq!(
            read_back(&rendered.path),
            (Some(ImageFormat::Webp), Size::new(100, 100))
        );

        let (_, rendered) = render(&input, ImageFormat::Jpeg, "rotate 90 crop top 10% avif").await;
        assert_eq!(rendered.size, Size::new(300, 360));
        assert_eq!(
            read_back(&rendered.path),
            (Some(ImageFormat::Avif), Size::new(300, 360))
        );

        let (_, rendered) = render(&input, ImageFormat::Jpeg, "200x200 fill png").await;
        assert_eq!(
            read_back(&rendered.path),
            (Some(ImageFormat::Png), Size::new(200, 200))
        );

        let (_, rendered) = render(&input, ImageFormat::Jpeg, "5000").await;
        assert_eq!(rendered.notes, [Note::NotEnlarged]);
        assert_eq!(rendered.format, ImageFormat::Jpeg);
    }

    #[tokio::test]
    async fn borders_are_trimmed() {
        if !available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        noise(dir.path(), "inner.v");
        vips(
            dir.path(),
            &["embed", "inner.v", "framed.png", "50", "40", "500", "380"],
        );

        let input = dir.path().join("framed.png");
        let (_, rendered) = render(&input, ImageFormat::Png, "crop trim").await;
        assert_eq!(rendered.size, Size::new(400, 300));
    }

    #[tokio::test]
    async fn animations_stay_animated_when_they_can() {
        if !available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let input = animation(dir.path());

        let (probe, rendered) = render(&input, ImageFormat::Gif, "crop 50x40+10+10 webp").await;
        assert!(probe.is_animated());
        assert_eq!((rendered.size, rendered.frames), (Size::new(50, 40), 3));
        let header = Command::new("vipsheader")
            .arg("-a")
            .arg(&rendered.path)
            .output()
            .unwrap();
        let header = String::from_utf8(header.stdout).unwrap();
        assert!(header.contains("n-pages: 3"), "{header}");

        let (_, rendered) = render(&input, ImageFormat::Gif, "jpg").await;
        assert_eq!(rendered.frames, 1);
        assert_eq!(rendered.notes, [Note::FirstFrameOnly]);
    }

    #[tokio::test]
    async fn target_sizes_pick_the_best_quality_that_fits() {
        if !available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let input = noise(dir.path(), "in.png");

        let (_, roomy) = render(&input, ImageFormat::Png, "webp 2mb").await;
        assert_eq!(roomy.quality, Quality::new(95));
        assert!(roomy.notes.is_empty());

        let (_, tight) = render(&input, ImageFormat::Png, "jpg 1kb").await;
        assert_eq!(tight.quality, Quality::new(40));
        assert_eq!(tight.notes, [Note::TargetMissed { target: 1024 }]);
    }
}
