//! Processing files, without Telegram: what [`MediaState`] holds and the jobs
//! it runs.

use std::{
    io,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

use tempfile::TempDir;

use super::{
    cache::Cache,
    image::{
        engine::{ImageEngine, ImageError, Probe, Render, Rendered, Workshop},
        recipe::Recipe,
    },
    kind::Kind,
    settings::MediaSettings,
    tool::{Jobs, Sandbox},
};

/// What the module's handlers share, besides the app's context.
#[derive(Debug)]
pub struct MediaState {
    pub images: Arc<dyn ImageEngine>,
    pub jobs: Jobs,
    /// Opened on first use, in the configured directory.
    cache: Mutex<Option<Arc<Cache>>>,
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
            cache: Mutex::default(),
        }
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

    /// The image at `input` rendered with `recipe`, once a job slot is free.
    pub async fn render_image(
        &self,
        settings: &MediaSettings,
        input: &Path,
        recipe: &Recipe,
    ) -> Result<Finished, MediaError> {
        let Some(Kind::Image(format)) = Kind::of_file(input).await? else {
            return Err(MediaError::NotAnImage);
        };
        let _job = self.jobs.start(settings.max_concurrent).await;
        let dir = tempfile::tempdir()?;
        let workshop = Workshop {
            sandbox: Sandbox {
                dir: dir.path(),
                timeout: settings.timeout(),
            },
            tools: &settings.tools,
        };

        let probe = self.images.probe(workshop, input, format).await?;
        if probe.pixels() > settings.max_pixels {
            let megapixels = |pixels: u64| pixels.div_ceil(1_000_000);
            return Err(MediaError::TooManyPixels(
                megapixels(probe.pixels()),
                megapixels(settings.max_pixels),
            ));
        }
        let rendered = self
            .images
            .render(
                workshop,
                Render {
                    input,
                    probe: &probe,
                    recipe,
                    defaults: &settings.defaults,
                },
            )
            .await?;
        Ok(Finished {
            probe,
            rendered,
            _dir: dir,
        })
    }
}
