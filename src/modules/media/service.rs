//! Processing files, without Telegram: what [`MediaState`] holds and the jobs
//! it runs.

use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use tempfile::TempDir;

use super::{
    cache::Cache,
    debounce::Debounce,
    image::{
        engine::{ImageEngine, ImageError, Probe, Render, Rendered, Still, Workshop},
        geometry::{Point, Rect, Size},
        recipe::Recipe,
    },
    kind::Kind,
    metadata::{self, Metadata},
    settings::MediaSettings,
    tool::{Jobs, Sandbox, ToolError},
};

/// The longest side of a crop's preview.
const PREVIEW_SIDE: u32 = 1280;

/// What the module's handlers share, besides the app's context.
#[derive(Debug)]
pub struct MediaState {
    pub images: Arc<dyn ImageEngine>,
    pub jobs: Jobs,
    /// The crop pickers' pending previews, by session.
    pub previews: Debounce,
    /// Opened on first use, in the configured directory.
    cache: Mutex<Option<Arc<Cache>>>,
}

/// A crop's preview, kept until this is dropped.
#[derive(Debug)]
pub struct Previewed {
    pub path: PathBuf,
    _dir: TempDir,
}

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error(
        "that isn't an image I can read: send a JPEG, PNG, WebP, GIF, HEIC, AVIF, JPEG XL, TIFF \
         or SVG"
    )]
    NotAnImage,
    #[error("that image is too big: {0} megapixels, over the {1} allowed")]
    TooManyPixels(u64, u64),
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Tool(#[from] ToolError),
    #[error("couldn't work on the file: {0}")]
    Io(#[from] io::Error),
}

/// A rendered image, kept until this is dropped.
#[derive(Debug)]
pub struct Finished {
    pub probe: Probe,
    pub rendered: Rendered,
    _dir: TempDir,
}

impl MediaState {
    pub fn new(images: Arc<dyn ImageEngine>) -> Self {
        Self {
            images,
            jobs: Jobs::default(),
            previews: Debounce::default(),
            cache: Mutex::default(),
        }
    }

    /// The metadata of the file at `input`; `None` when exiftool isn't
    /// installed.
    pub async fn metadata(
        &self,
        settings: &MediaSettings,
        input: &Path,
    ) -> Result<Option<Metadata>, MediaError> {
        let _job = self.jobs.start(settings.max_concurrent).await;
        let dir = tempfile::tempdir()?;
        let sandbox = Sandbox {
            dir: dir.path(),
            timeout: settings.timeout(),
        };
        match metadata::read(&sandbox, &settings.tools.exiftool(), input).await {
            Ok(metadata) => Ok(Some(metadata)),
            Err(error) if error.is_missing() => {
                tracing::debug!(%error, "no metadata without exiftool");
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// A preview of what `crop` keeps of the image at `input` (probed as
    /// `probe`), rotated and flipped as `recipe` says.
    pub async fn preview_crop(
        &self,
        settings: &MediaSettings,
        input: &Path,
        probe: &Probe,
        recipe: &Recipe,
        crop: Rect,
    ) -> Result<Previewed, MediaError> {
        let _job = self.jobs.start(settings.max_concurrent).await;
        let dir = tempfile::tempdir()?;
        let still = Still {
            input,
            probe,
            recipe,
        };
        let path = self
            .images
            .preview(workshop(settings, dir.path()), still, crop, PREVIEW_SIDE)
            .await?;
        Ok(Previewed { path, _dir: dir })
    }

    /// Where a smart crop of `size` centres in the image at `input`, rotated
    /// and flipped as `recipe` says.
    pub async fn focus(
        &self,
        settings: &MediaSettings,
        input: &Path,
        probe: &Probe,
        recipe: &Recipe,
        size: Size,
    ) -> Result<Point, MediaError> {
        let _job = self.jobs.start(settings.max_concurrent).await;
        let dir = tempfile::tempdir()?;
        let still = Still {
            input,
            probe,
            recipe,
        };
        Ok(self
            .images
            .focus(workshop(settings, dir.path()), still, size)
            .await?)
    }

    /// The cache, in the directory the settings name.
    pub fn cache(&self, settings: &MediaSettings) -> io::Result<Arc<Cache>> {
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = settings.cache_dir();
        match &*cache {
            Some(open) if open.dir() == dir => Ok(Arc::clone(open)),
            _ => {
                let open = Arc::new(Cache::open(dir)?);
                *cache = Some(Arc::clone(&open));
                Ok(open)
            }
        }
    }

    /// What the image at `input` is, once a job slot is free.
    pub async fn probe_image(
        &self,
        settings: &MediaSettings,
        input: &Path,
    ) -> Result<Probe, MediaError> {
        let _job = self.jobs.start(settings.max_concurrent).await;
        let dir = tempfile::tempdir()?;
        self.check(&workshop(settings, dir.path()), settings, input)
            .await
    }

    /// The image at `input` rendered with `recipe`, once a job slot is free.
    pub async fn render_image(
        &self,
        settings: &MediaSettings,
        input: &Path,
        recipe: &Recipe,
    ) -> Result<Finished, MediaError> {
        let _job = self.jobs.start(settings.max_concurrent).await;
        let dir = tempfile::tempdir()?;
        let workshop = workshop(settings, dir.path());
        let probe = self.check(&workshop, settings, input).await?;
        let render = Render {
            input,
            probe: &probe,
            recipe,
            defaults: &settings.defaults,
        };
        let rendered = self.images.render(workshop, render).await?;
        Ok(Finished {
            probe,
            rendered,
            _dir: dir,
        })
    }

    /// What the image at `input` is, if it is one small enough to work on.
    async fn check(
        &self,
        workshop: &Workshop<'_>,
        settings: &MediaSettings,
        input: &Path,
    ) -> Result<Probe, MediaError> {
        let Some(Kind::Image(format)) = Kind::of_file(input).await? else {
            return Err(MediaError::NotAnImage);
        };
        let probe = self.images.probe(*workshop, input, format).await?;
        if probe.pixels() > settings.max_pixels {
            let megapixels = |pixels: u64| pixels.div_ceil(1_000_000);
            return Err(MediaError::TooManyPixels(
                megapixels(probe.pixels()),
                megapixels(settings.max_pixels),
            ));
        }
        Ok(probe)
    }
}

fn workshop<'a>(settings: &'a MediaSettings, dir: &'a Path) -> Workshop<'a> {
    Workshop {
        sandbox: Sandbox {
            dir,
            timeout: settings.timeout(),
        },
        tools: &settings.tools,
    }
}
