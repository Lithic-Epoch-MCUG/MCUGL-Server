use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use mcugs_protocol::{LogEntry, LogStream, ServerState};
use regex::Regex;
use tokio::sync::broadcast;

pub const DEFAULT_RING_CAPACITY: usize = 2000;
const BROADCAST_CAPACITY: usize = 1024;

#[derive(Debug, Clone)]
pub struct StatusUpdate {
    pub status: ServerState,
    pub pid: Option<u32>,
}

/// Bounded in-memory ring buffer + broadcast fan-out for a single server's logs and status.
pub struct LogHub {
    capacity: usize,
    seq: AtomicU64,
    buffer: Mutex<VecDeque<LogEntry>>,
    log_tx: broadcast::Sender<LogEntry>,
    status_tx: broadcast::Sender<StatusUpdate>,
}

impl LogHub {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(64);
        let (log_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let (status_tx, _) = broadcast::channel(64);
        Self {
            capacity: cap,
            seq: AtomicU64::new(0),
            buffer: Mutex::new(VecDeque::with_capacity(cap)),
            log_tx,
            status_tx,
        }
    }

    pub fn push(&self, stream: LogStream, line: String) -> LogEntry {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let entry = LogEntry {
            seq,
            ts: Utc::now(),
            stream,
            line,
        };
        if let Ok(mut buf) = self.buffer.lock() {
            if buf.len() >= self.capacity {
                buf.pop_front();
            }
            buf.push_back(entry.clone());
        }
        let _ = self.log_tx.send(entry.clone());
        entry
    }

    pub fn emit_status(&self, status: ServerState, pid: Option<u32>) {
        let _ = self.status_tx.send(StatusUpdate { status, pid });
    }

    pub fn subscribe_logs(&self) -> broadcast::Receiver<LogEntry> {
        self.log_tx.subscribe()
    }

    pub fn subscribe_status(&self) -> broadcast::Receiver<StatusUpdate> {
        self.status_tx.subscribe()
    }

    /// Return the most recent `limit` lines (optionally filtered by `grep` regex).
    pub fn recent(&self, limit: usize, grep: Option<&Regex>) -> Vec<LogEntry> {
        let Ok(buf) = self.buffer.lock() else {
            return Vec::new();
        };
        if limit == 0 {
            return Vec::new();
        }
        let iter = buf
            .iter()
            .filter(|e| grep.is_none_or(|re| re.is_match(&e.line)));
        let matched: Vec<LogEntry> = iter.cloned().collect();
        if matched.len() <= limit {
            matched
        } else {
            matched[matched.len() - limit..].to_vec()
        }
    }
}

impl Default for LogHub {
    fn default() -> Self {
        Self::new(DEFAULT_RING_CAPACITY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ring_buffer_bounds_and_grep() {
        let hub = LogHub::new(64);
        for i in 0..100 {
            let line = if i % 10 == 0 {
                format!("ERROR line {i}")
            } else {
                format!("INFO line {i}")
            };
            hub.push(LogStream::Stdout, line);
        }
        let all = hub.recent(100, None);
        assert_eq!(all.len(), 64);
        assert_eq!(all.first().unwrap().seq, 37);
        assert_eq!(all.last().unwrap().seq, 100);

        let re = Regex::new("ERROR").unwrap();
        let errs = hub.recent(10, Some(&re));
        assert!(errs.iter().all(|e| e.line.contains("ERROR")));
        assert!(!errs.is_empty());
    }
}
