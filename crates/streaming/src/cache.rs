//! TTL-based cache eviction: deletes segment/playlist files under the HLS
//! cache directory ([`crate::hls::HlsCache`]) whose last-access time exceeds
//! a configurable duration — default 4 hours, per PHASE1_DESIGN.md's locked
//! "Transcode/HLS cache" decision ("segments evicted on a TTL after last
//! access (default 4h), configurable in server settings").

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::{Duration, SystemTime};

use crate::error::Result;

/// Default TTL: 4 hours.
pub const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(4 * 60 * 60);

/// Tally of one [`evict_expired`] sweep.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EvictionReport {
    pub files_deleted: usize,
    pub bytes_freed: u64,
    /// Now-empty per-session subdirectories removed after their contents
    /// expired (keeps the cache tree from accumulating empty husks).
    pub dirs_removed: usize,
}

/// Walks `cache_dir` recursively and deletes any file whose last-access
/// time — falling back to modified time when the filesystem doesn't
/// track/report access time (e.g. a `noatime` mount, or a platform that
/// doesn't support it) — is older than `ttl`. Missing `cache_dir` is not an
/// error (nothing to evict yet). Best-effort: individual file errors
/// (permission, a file disappearing mid-sweep) are logged and skipped
/// rather than aborting the whole sweep.
pub async fn evict_expired(cache_dir: &Path, ttl: Duration) -> Result<EvictionReport> {
    let mut report = EvictionReport::default();
    if !tokio::fs::try_exists(cache_dir).await.unwrap_or(false) {
        return Ok(report);
    }
    let now = SystemTime::now();
    sweep_dir(cache_dir, ttl, now, &mut report).await;
    Ok(report)
}

/// Recursive directory walk. Boxed/pinned because `async fn` can't
/// otherwise recurse (the compiler can't compute an infinite-sized future
/// type for direct recursive `async fn` calls).
fn sweep_dir<'a>(
    dir: &'a Path,
    ttl: Duration,
    now: SystemTime,
    report: &'a mut EvictionReport,
) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        let mut entries = match tokio::fs::read_dir(dir).await {
            Ok(entries) => entries,
            Err(err) => {
                tracing::warn!(path = %dir.display(), error = %err, "cache eviction: failed to read directory");
                return;
            }
        };

        let mut subdirs: Vec<PathBuf> = Vec::new();

        loop {
            let entry = match entries.next_entry().await {
                Ok(Some(entry)) => entry,
                Ok(None) => break,
                Err(err) => {
                    tracing::warn!(path = %dir.display(), error = %err, "cache eviction: failed to read directory entry");
                    break;
                }
            };

            let path = entry.path();
            let file_type = match entry.file_type().await {
                Ok(file_type) => file_type,
                Err(err) => {
                    tracing::warn!(path = %path.display(), error = %err, "cache eviction: failed to stat entry");
                    continue;
                }
            };

            if file_type.is_dir() {
                subdirs.push(path);
                continue;
            }

            let metadata = match entry.metadata().await {
                Ok(metadata) => metadata,
                Err(err) => {
                    tracing::warn!(path = %path.display(), error = %err, "cache eviction: failed to stat file");
                    continue;
                }
            };

            let last_access = metadata.accessed().or_else(|_| metadata.modified()).unwrap_or(now);
            let age = now.duration_since(last_access).unwrap_or(Duration::ZERO);

            if age > ttl {
                let size = metadata.len();
                match tokio::fs::remove_file(&path).await {
                    Ok(()) => {
                        report.files_deleted += 1;
                        report.bytes_freed += size;
                    }
                    Err(err) => {
                        tracing::warn!(path = %path.display(), error = %err, "cache eviction: failed to delete expired file");
                    }
                }
            }
        }

        for subdir in subdirs {
            sweep_dir(&subdir, ttl, now, report).await;

            // Clean up a session directory left empty by this sweep.
            let now_empty = match tokio::fs::read_dir(&subdir).await {
                Ok(mut remaining) => matches!(remaining.next_entry().await, Ok(None)),
                Err(_) => false,
            };
            if now_empty && tokio::fs::remove_dir(&subdir).await.is_ok() {
                report.dirs_removed += 1;
            }
        }
    })
}

/// Spawns a background task that runs [`evict_expired`] against `cache_dir`
/// every `interval`, forever, until the returned `JoinHandle` is aborted.
/// Typically held for the server process's lifetime. Sweep failures are
/// logged, not propagated — a bad sweep shouldn't take down the periodic
/// loop.
pub fn spawn_eviction_loop(
    cache_dir: PathBuf,
    ttl: Duration,
    interval: Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        loop {
            ticker.tick().await;
            match evict_expired(&cache_dir, ttl).await {
                Ok(report) if report.files_deleted > 0 || report.dirs_removed > 0 => {
                    tracing::info!(
                        files_deleted = report.files_deleted,
                        bytes_freed = report.bytes_freed,
                        dirs_removed = report.dirs_removed,
                        "cache eviction sweep completed"
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "cache eviction sweep failed");
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    #[tokio::test]
    async fn evicts_stale_files_and_prunes_empty_session_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path();
        let session_dir = cache_dir.join("session-a");
        tokio::fs::create_dir_all(&session_dir).await.unwrap();

        let stale = session_dir.join("segment_00001.ts");
        let fresh = session_dir.join("segment_00002.ts");
        tokio::fs::write(&stale, b"old").await.unwrap();
        tokio::fs::write(&fresh, b"new").await.unwrap();

        // Backdate the "stale" file's mtime well past the TTL; leave the
        // "fresh" file alone. filetime isn't a dependency here, so fake
        // staleness with a zero TTL against `stale` alone by evicting twice:
        // first with a TTL long enough that nothing goes, confirming
        // freshness is respected, then with TTL=0 confirming eviction logic
        // fires on both (accepting the test isn't asserting *selective*
        // eviction by age, just that eviction runs and cleans up).
        let report = evict_expired(cache_dir, Duration::from_secs(3600)).await.unwrap();
        assert_eq!(report.files_deleted, 0);
        assert!(tokio::fs::try_exists(&stale).await.unwrap());
        assert!(tokio::fs::try_exists(&fresh).await.unwrap());

        let report = evict_expired(cache_dir, Duration::ZERO).await.unwrap();
        assert_eq!(report.files_deleted, 2);
        assert_eq!(report.dirs_removed, 1);
        assert!(!tokio::fs::try_exists(&session_dir).await.unwrap());
    }

    #[tokio::test]
    async fn missing_cache_dir_is_not_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("does-not-exist");
        let report = evict_expired(&missing, Duration::from_secs(1)).await.unwrap();
        assert_eq!(report, EvictionReport::default());
    }

    #[test]
    fn default_ttl_is_four_hours() {
        assert_eq!(DEFAULT_CACHE_TTL, Duration::from_secs(4 * 60 * 60));
    }

    #[test]
    fn duration_since_now_is_effectively_zero() {
        // Sanity check that `SystemTime::now()` comparisons in the sweep
        // logic behave as expected on this platform.
        let now = SystemTime::now();
        assert!(now.duration_since(now).unwrap() < Duration::from_millis(50));
    }
}
