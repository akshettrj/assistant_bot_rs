//! Downloaded files kept on disk, so that working on a file again (a preview,
//! another recipe) doesn't download it again. Files are named by a key
//! (Telegram's `file_unique_id`), and the least recently used go first once
//! the cache is over its size.

use std::{
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use tokio::sync::Mutex;

#[derive(Debug)]
pub struct Cache {
    dir: PathBuf,
    /// Held while adding a file, so that evictions don't race.
    adding: Mutex<()>,
}

impl Cache {
    /// The cache in `dir`, which is made if needed.
    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            adding: Mutex::new(()),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file of `key`, fetched with `fetch` if it isn't cached, then the
    /// cache trimmed to `limit` bytes (sparing this file).
    pub async fn get_or_fetch<F, Fut, E>(
        &self,
        key: &str,
        limit: u64,
        fetch: F,
    ) -> Result<PathBuf, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Vec<u8>, E>>,
        E: From<io::Error>,
    {
        let path = self.path(key)?;
        if touch(&path).await? {
            return Ok(path);
        }
        let bytes = fetch().await?;

        let _adding = self.adding.lock().await;
        let (dir, target) = (self.dir.clone(), path.clone());
        tokio::task::spawn_blocking(move || -> io::Result<()> {
            let mut file = tempfile::NamedTempFile::new_in(&dir)?;
            io::Write::write_all(&mut file, &bytes)?;
            file.persist(&target).map_err(|error| error.error)?;
            evict(&dir, limit, &target)
        })
        .await
        .map_err(io::Error::other)??;
        Ok(path)
    }

    fn path(&self, key: &str) -> io::Result<PathBuf> {
        let valid = !key.is_empty()
            && !key.starts_with('.')
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !valid {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("`{key}` is not a cache key"),
            ));
        }
        Ok(self.dir.join(key))
    }
}

/// Marks `path` as just used; `false` if it doesn't exist.
async fn touch(path: &Path) -> io::Result<bool> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(
        move || match std::fs::File::options().append(true).open(&path) {
            Ok(file) => file.set_modified(SystemTime::now()).map(|()| true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        },
    )
    .await
    .map_err(io::Error::other)?
}

/// Deletes the least recently used files of `dir` until they take at most
/// `limit` bytes, never `keep`.
fn evict(dir: &Path, limit: u64, keep: &Path) -> io::Result<()> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        // Files being written start with a dot.
        let hidden = entry.file_name().to_string_lossy().starts_with('.');
        if metadata.is_file() && !hidden {
            files.push((metadata.modified()?, metadata.len(), entry.path()));
        }
    }
    let mut total: u64 = files.iter().map(|(_, len, _)| len).sum();
    files.sort();
    for (_, len, path) in files {
        if total <= limit {
            break;
        }
        if path == keep {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => total -= len,
            Err(error) if error.kind() == io::ErrorKind::NotFound => total -= len,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    async fn put(cache: &Cache, key: &str, bytes: usize, limit: u64) -> PathBuf {
        cache
            .get_or_fetch(key, limit, || async { Ok::<_, io::Error>(vec![0; bytes]) })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn cached_files_are_not_fetched_again() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path().join("media")).unwrap();
        let path = put(&cache, "abc", 10, 1000).await;
        assert_eq!(std::fs::read(&path).unwrap().len(), 10);

        let again = cache
            .get_or_fetch("abc", 1000, || async {
                Err::<Vec<u8>, _>(io::Error::other("fetched again"))
            })
            .await
            .unwrap();
        assert_eq!(again, path);
    }

    #[tokio::test]
    async fn the_least_recently_used_files_go_first() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let old = put(&cache, "old", 40, 100).await;
        // Modification times can be coarse.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let used = put(&cache, "used", 40, 100).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        put(&cache, "old", 0, 100).await;
        tokio::time::sleep(Duration::from_millis(20)).await;

        let new = put(&cache, "new", 40, 100).await;
        assert!(old.exists(), "recently used");
        assert!(!used.exists(), "least recently used");
        assert!(new.exists());

        // A file bigger than the whole cache is still kept, alone.
        let big = put(&cache, "big", 500, 100).await;
        assert!(big.exists() && !old.exists() && !new.exists());
    }

    #[tokio::test]
    async fn keys_are_file_names() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        for key in ["", "../x", ".hidden", "a/b"] {
            let result = cache
                .get_or_fetch(key, 100, || async { Ok::<_, io::Error>(vec![1]) })
                .await;
            assert!(result.is_err(), "{key}");
        }
        put(&cache, "AgAD-x_1.preview", 1, 100).await;
    }
}
