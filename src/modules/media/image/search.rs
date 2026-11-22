//! Compressing to a size: a binary search over an encoder's levels, from the
//! best quality to the smallest file, for the best one that fits.

use std::future::Future;

/// The most encodes a search makes: one at the smallest level, then a binary
/// search over 64 levels.
pub const MAX_TRIES: usize = 7;

/// Where a search ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The level chosen: the best that fits, or else the smallest.
    pub level: usize,
    /// Whether it fits.
    pub fits: bool,
}

/// The best of `levels` levels whose result is at most `target` bytes, given
/// the size `size_at` encodes each level to. Levels go from the best quality
/// (0) to the smallest file, so sizes are taken to shrink as levels grow.
/// At most [`MAX_TRIES`] encodes are made; a search cut short keeps the best
/// level known to fit.
pub async fn best_fit<F, Fut, E>(levels: usize, target: u64, mut size_at: F) -> Result<Outcome, E>
where
    F: FnMut(usize) -> Fut,
    Fut: Future<Output = Result<u64, E>>,
{
    assert!(levels > 0, "a search needs levels");
    let smallest = levels - 1;
    if size_at(smallest).await? > target {
        return Ok(Outcome {
            level: smallest,
            fits: false,
        });
    }

    // `high` always fits.
    let (mut low, mut high) = (0, smallest);
    let mut tries = 1;
    while low < high && tries < MAX_TRIES {
        let middle = (low + high) / 2;
        tries += 1;
        if size_at(middle).await? <= target {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    Ok(Outcome {
        level: high,
        fits: true,
    })
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, convert::Infallible};

    use proptest::prelude::*;

    use super::*;

    /// A search over `sizes`, with the levels it tried.
    fn search(sizes: &[u64], target: u64) -> (Outcome, Vec<usize>) {
        let tried = RefCell::new(Vec::new());
        let outcome = futures::executor::block_on(best_fit(sizes.len(), target, |level| {
            tried.borrow_mut().push(level);
            let size = sizes[level];
            async move { Ok::<_, Infallible>(size) }
        }))
        .unwrap();
        (outcome, tried.into_inner())
    }

    #[test]
    fn the_smallest_is_kept_when_nothing_fits() {
        let (outcome, tried) = search(&[900, 800, 700], 600);
        assert_eq!(
            outcome,
            Outcome {
                level: 2,
                fits: false
            }
        );
        assert_eq!(tried, [2]);
    }

    #[test]
    fn the_best_level_that_fits_is_found() {
        let (outcome, _) = search(&[900, 800, 700, 600, 500], 650);
        assert_eq!(
            outcome,
            Outcome {
                level: 3,
                fits: true
            }
        );
        assert_eq!(search(&[100, 90], 1000).0.level, 0);
    }

    proptest! {
        #[test]
        fn searches_find_the_best_fit_in_few_tries(
            mut sizes in proptest::collection::vec(1u64..10_000, 1..=64),
            target in 1u64..10_000,
        ) {
            sizes.sort_unstable_by(|a, b| b.cmp(a));
            let (outcome, tried) = search(&sizes, target);
            prop_assert!(tried.len() <= MAX_TRIES);
            match sizes.iter().position(|size| *size <= target) {
                Some(best) => prop_assert_eq!(outcome, Outcome { level: best, fits: true }),
                None => prop_assert!(!outcome.fits),
            }
        }
    }
}
