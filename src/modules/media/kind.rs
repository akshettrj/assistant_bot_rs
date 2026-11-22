//! What a file is, from its first bytes, never its name or MIME type. Each
//! kind has its recipe, its engine and its command; only images so far.

use std::{io, path::Path};

use tokio::io::AsyncReadExt;

use super::image::format::ImageFormat;

/// How much of a file is read to tell what it is.
const SNIFFED: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Image(ImageFormat),
}

impl Kind {
    /// The kind of a file starting with `bytes`, if it is one of ours.
    pub fn sniff(bytes: &[u8]) -> Option<Self> {
        ImageFormat::sniff(bytes).map(Self::Image)
    }

    /// The kind of the file at `path`.
    pub async fn of_file(path: &Path) -> io::Result<Option<Self>> {
        let mut file = tokio::fs::File::open(path).await?;
        let mut head = Vec::with_capacity(SNIFFED);
        (&mut file)
            .take(SNIFFED as u64)
            .read_to_end(&mut head)
            .await?;
        Ok(Self::sniff(&head))
    }
}
