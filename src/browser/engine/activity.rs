//! AI 工具呼叫紀錄（給 UI 面板顯示用），只保留最近的 `MAX_ENTRIES` 筆。

use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::browser::domain::models::{ActivityEntry, ActivityStatus};
use crate::browser::domain::text::one_line;

pub const MAX_ENTRIES: usize = 50;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub struct ActivityLog {
    entries: VecDeque<ActivityEntry>,
}

impl ActivityLog {
    pub fn new() -> Self {
        ActivityLog {
            entries: VecDeque::new(),
        }
    }

    pub fn start(&mut self, id: u64, tool: &str, summary: String) {
        self.entries.push_front(ActivityEntry {
            id,
            tool: tool.to_string(),
            summary,
            status: ActivityStatus::Running,
            started_at_ms: now_ms(),
            duration_ms: None,
            message: None,
        });
        self.entries.truncate(MAX_ENTRIES);
    }

    pub fn finish(&mut self, id: u64, ok: bool, message: &str) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.status = if ok {
                ActivityStatus::Ok
            } else {
                ActivityStatus::Error
            };
            entry.duration_ms = Some(now_ms().saturating_sub(entry.started_at_ms));
            entry.message = Some(one_line(message, 160));
        }
    }

    pub fn snapshot(&self) -> Vec<ActivityEntry> {
        self.entries.iter().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_entry_comes_first_and_starts_running() {
        let mut log = ActivityLog::new();
        log.start(1, "navigate", "a.com".into());
        log.start(2, "click", "ref 3".into());
        let snap = log.snapshot();
        assert_eq!(snap.iter().map(|e| e.id).collect::<Vec<_>>(), vec![2, 1]);
        assert_eq!(snap[0].status, ActivityStatus::Running);
        assert_eq!(snap[0].tool, "click");
        assert_eq!(snap[0].summary, "ref 3");
        assert!(snap[0].duration_ms.is_none());
        assert!(snap[0].message.is_none());
    }

    #[test]
    fn finish_marks_ok_or_error_with_duration() {
        let mut log = ActivityLog::new();
        log.start(1, "a", String::new());
        log.start(2, "b", String::new());
        log.finish(1, true, "done");
        log.finish(2, false, "boom");
        let snap = log.snapshot();
        let by_id = |id| snap.iter().find(|e| e.id == id).unwrap();
        assert_eq!(by_id(1).status, ActivityStatus::Ok);
        assert_eq!(by_id(2).status, ActivityStatus::Error);
        assert!(by_id(1).duration_ms.is_some());
        assert_eq!(by_id(2).message.as_deref(), Some("boom"));
    }

    #[test]
    fn finish_message_is_squashed_to_one_line_and_truncated() {
        let mut log = ActivityLog::new();
        log.start(1, "snapshot", String::new());
        log.finish(1, true, &format!("line1\nline2 {}", "x".repeat(500)));
        let msg = log.snapshot()[0].message.clone().unwrap();
        assert!(!msg.contains('\n'));
        assert!(msg.starts_with("line1 line2 "));
        assert_eq!(msg.chars().count(), 160 + 1); // 160 字 + 結尾的 …
        assert!(msg.ends_with('…'));
    }

    #[test]
    fn finish_with_unknown_id_is_ignored() {
        let mut log = ActivityLog::new();
        log.start(1, "a", String::new());
        log.finish(99, true, "x");
        assert_eq!(log.snapshot()[0].status, ActivityStatus::Running);
    }

    #[test]
    fn only_the_latest_entries_are_kept() {
        let mut log = ActivityLog::new();
        for id in 1..=(MAX_ENTRIES as u64 + 10) {
            log.start(id, "t", String::new());
        }
        let snap = log.snapshot();
        assert_eq!(snap.len(), MAX_ENTRIES);
        assert_eq!(snap[0].id, MAX_ENTRIES as u64 + 10);
        assert_eq!(snap.last().unwrap().id, 11);
    }
}
