//! Session play queue and sleep timer. Neither is written into the library.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::m3u;

/// One CUE track in the session queue. `cue_path` lets the queue load a sheet
/// that is not currently open; the track number survives CUE index edits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CueQueueItem {
    pub cue_path: PathBuf,
    pub track_number: u32,
    pub title: String,
    pub artist: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueueItem {
    Library(PathBuf),
    Cue(CueQueueItem),
}

impl From<PathBuf> for QueueItem {
    fn from(path: PathBuf) -> Self {
        Self::Library(path)
    }
}

#[derive(Clone, Debug, Default)]
pub struct PlayQueue {
    items: Vec<QueueItem>,
}

impl PlayQueue {
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn items(&self) -> &[QueueItem] {
        &self.items
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn push_back(&mut self, item: impl Into<QueueItem>) {
        self.items.push(item.into());
    }

    pub fn push_front(&mut self, item: impl Into<QueueItem>) {
        self.items.insert(0, item.into());
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.items.len() {
            self.items.remove(index);
        }
    }

    pub fn front(&self) -> Option<&QueueItem> {
        self.items.first()
    }

    /// Only a library queue item can match an engine path directly; a CUE
    /// item carries its own range and is resolved by the caller.
    pub fn front_matches(&self, path: &Path) -> bool {
        matches!(
            self.front(),
            Some(QueueItem::Library(front)) if m3u::same_path(front, path)
        )
    }

    pub fn pop_front(&mut self) -> Option<QueueItem> {
        if self.items.is_empty() {
            None
        } else {
            Some(self.items.remove(0))
        }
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
    fn queue_keeps_order_and_cue_items() {
        let mut q = PlayQueue::default();
        q.push_back(QueueItem::Cue(CueQueueItem {
            cue_path: PathBuf::from("album.cue"),
            track_number: 2,
            title: "Second".into(),
            artist: "Artist".into(),
        }));
        q.push_back(PathBuf::from("a.flac"));
        q.push_front(PathBuf::from("next.flac"));
        assert_eq!(q.len(), 3);
        assert!(q.front_matches(Path::new("next.flac")));
        assert_eq!(
            q.pop_front(),
            Some(QueueItem::Library(PathBuf::from("next.flac")))
        );
        // A CUE item carries its own range, so an engine path must not consume it.
        assert!(!q.front_matches(Path::new("a.flac")));
        assert!(matches!(q.pop_front(), Some(QueueItem::Cue(_))));
        assert_eq!(q.len(), 1);
        assert_eq!(
            q.pop_front(),
            Some(QueueItem::Library(PathBuf::from("a.flac")))
        );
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
