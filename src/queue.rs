//! Session play queue and sleep timer. Neither is written into the library.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::m3u;

#[derive(Clone, Debug, Default)]
pub struct PlayQueue {
    paths: Vec<PathBuf>,
}

impl PlayQueue {
    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    pub fn clear(&mut self) {
        self.paths.clear();
    }

    pub fn push_back(&mut self, path: PathBuf) {
        self.paths.push(path);
    }

    pub fn push_front(&mut self, path: PathBuf) {
        self.paths.insert(0, path);
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.paths.len() {
            self.paths.remove(index);
        }
    }

    pub fn front(&self) -> Option<&Path> {
        self.paths.first().map(PathBuf::as_path)
    }

    pub fn front_matches(&self, path: &Path) -> bool {
        self.front().is_some_and(|front| m3u::same_path(front, path))
    }

    pub fn pop_front(&mut self) -> Option<PathBuf> {
        if self.paths.is_empty() {
            None
        } else {
            Some(self.paths.remove(0))
        }
    }

    /// Drop leading paths `playable` rejects, then pop the first accepted index.
    pub fn pop_playable(&mut self, mut playable: impl FnMut(&Path) -> Option<usize>) -> Option<usize> {
        while let Some(path) = self.paths.first().cloned() {
            if let Some(idx) = playable(&path) {
                self.paths.remove(0);
                return Some(idx);
            }
            self.paths.remove(0);
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SleepPlan {
    Off,
    Deadline(Instant),
    /// Pause when the current track finishes, without starting the next one.
    EndOfTrack,
}

impl SleepPlan {
    pub fn minutes_from_now(mins: u64) -> Self {
        let mins = mins.clamp(1, 240);
        Self::Deadline(Instant::now() + Duration::from_secs(mins * 60))
    }

    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        match *self {
            Self::Deadline(deadline) => Some(deadline.saturating_duration_since(now)),
            Self::Off | Self::EndOfTrack => None,
        }
    }

    pub fn due(&self, now: Instant) -> bool {
        matches!(*self, Self::Deadline(deadline) if now >= deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_front_plays_before_back_and_skips_missing() {
        let mut q = PlayQueue::default();
        q.push_back(PathBuf::from("a.flac"));
        q.push_back(PathBuf::from("gone.flac"));
        q.push_front(PathBuf::from("next.flac"));
        let played = q.pop_playable(|path| {
            if path.ends_with("gone.flac") {
                None
            } else if path.ends_with("next.flac") {
                Some(2)
            } else {
                Some(1)
            }
        });
        assert_eq!(played, Some(2));
        assert_eq!(q.len(), 2);
        let played = q.pop_playable(|path| {
            if path.ends_with("gone.flac") {
                None
            } else {
                Some(1)
            }
        });
        assert_eq!(played, Some(1));
        assert_eq!(q.len(), 1);
        let skipped = q.pop_playable(|path| {
            if path.ends_with("gone.flac") {
                None
            } else {
                Some(0)
            }
        });
        assert_eq!(skipped, None);
        assert!(q.is_empty());
    }

    #[test]
    fn front_match_ignores_case_and_slashes() {
        let mut q = PlayQueue::default();
        q.push_back(PathBuf::from(r"D:\Music\A.FLAC"));
        assert!(q.front_matches(Path::new("d:/music/a.flac")));
        q.remove(0);
        assert!(!q.front_matches(Path::new("d:/music/a.flac")));
    }

    #[test]
    fn sleep_deadline() {
        let now = Instant::now();
        let plan = SleepPlan::Deadline(now + Duration::from_secs(90));
        assert_eq!(plan.remaining(now).unwrap().as_secs(), 90);
        assert!(!plan.due(now));
        assert!(plan.due(now + Duration::from_secs(90)));
        assert!(SleepPlan::Off.remaining(now).is_none());
        assert!(!SleepPlan::EndOfTrack.due(now));
    }
}
