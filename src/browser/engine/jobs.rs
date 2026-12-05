//! 進行中的工具呼叫登記，以及頁面載入期間先排隊的腳本。

use std::collections::{HashMap, VecDeque};

use serde_json::Value;

/// 要在網頁裡執行的一段 JS。
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub id: u64,
    pub js: String,
    /// 執行後預期會換頁（例如 go_back），要等載入完成再回報。
    pub waits_nav: bool,
}

#[derive(Default)]
pub struct Jobs {
    last_id: u64,
    /// 內部請求 id -> 原本的 JSON-RPC id（還沒回報結果的）
    pending: HashMap<u64, Value>,
    /// 頁面載入中收到的腳本，等載入完成再執行
    deferred: VecDeque<Job>,
}

impl Jobs {
    /// 登記一個新的工具呼叫，回傳內部請求 id（從 1 開始遞增）。
    pub fn register(&mut self, rpc_id: Value) -> u64 {
        self.last_id += 1;
        self.pending.insert(self.last_id, rpc_id);
        self.last_id
    }

    /// 還沒回報結果（也就是還沒完成、沒逾時、沒被取消）。
    pub fn is_pending(&self, id: u64) -> bool {
        self.pending.contains_key(&id)
    }

    /// 結束一個呼叫，回傳它原本的 JSON-RPC id；已經結束過就回 `None`，
    /// 所以同一個呼叫不會被回報兩次（例如逾時之後才收到網頁的結果）。
    pub fn complete(&mut self, id: u64) -> Option<Value> {
        let rpc_id = self.pending.remove(&id)?;
        self.deferred.retain(|j| j.id != id);
        Some(rpc_id)
    }

    pub fn defer(&mut self, job: Job) {
        self.deferred.push_back(job);
    }

    pub fn is_deferred(&self, id: u64) -> bool {
        self.deferred.iter().any(|j| j.id == id)
    }

    pub fn pop_deferred(&mut self) -> Option<Job> {
        self.deferred.pop_front()
    }

    /// 把排隊中的腳本全部取出，回傳它們的 id（依排隊順序）。
    pub fn drain_deferred(&mut self) -> Vec<u64> {
        self.deferred.drain(..).map(|j| j.id).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn job(id: u64) -> Job {
        Job {
            id,
            js: format!("run({id})"),
            waits_nav: false,
        }
    }

    #[test]
    fn ids_start_at_one_and_increase() {
        let mut jobs = Jobs::default();
        assert_eq!(jobs.register(json!("a")), 1);
        assert_eq!(jobs.register(json!("b")), 2);
        assert_eq!(jobs.register(json!("c")), 3);
    }

    #[test]
    fn complete_returns_the_rpc_id_exactly_once() {
        let mut jobs = Jobs::default();
        let id = jobs.register(json!(42));
        assert!(jobs.is_pending(id));
        assert_eq!(jobs.complete(id), Some(json!(42)));
        assert!(!jobs.is_pending(id));
        assert_eq!(jobs.complete(id), None);
    }

    #[test]
    fn complete_unknown_id_is_none() {
        let mut jobs = Jobs::default();
        assert_eq!(jobs.complete(99), None);
    }

    #[test]
    fn complete_also_drops_the_deferred_job() {
        let mut jobs = Jobs::default();
        let id = jobs.register(json!(1));
        jobs.defer(job(id));
        assert!(jobs.is_deferred(id));
        jobs.complete(id);
        assert!(!jobs.is_deferred(id));
        assert!(jobs.pop_deferred().is_none());
    }

    #[test]
    fn deferred_jobs_come_out_in_order() {
        let mut jobs = Jobs::default();
        jobs.defer(job(1));
        jobs.defer(job(2));
        assert_eq!(jobs.pop_deferred().map(|j| j.id), Some(1));
        assert_eq!(jobs.pop_deferred().map(|j| j.id), Some(2));
        assert_eq!(jobs.pop_deferred(), None);
    }

    #[test]
    fn drain_deferred_returns_ids_in_order_and_empties_the_queue() {
        let mut jobs = Jobs::default();
        jobs.defer(job(3));
        jobs.defer(job(1));
        jobs.defer(job(2));
        assert_eq!(jobs.drain_deferred(), vec![3, 1, 2]);
        assert!(jobs.pop_deferred().is_none());
        assert!(jobs.drain_deferred().is_empty());
    }
}
