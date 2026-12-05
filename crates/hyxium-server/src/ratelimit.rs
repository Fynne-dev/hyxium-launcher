//! Pure in-memory rate limiter keyed by client IP address.
//!
//! Privacy guarantee: IP addresses are held ONLY in memory inside transient sliding windows,
//! periodically evicted once expired, and NEVER written to disk, SQLite, or logs.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy)]
pub enum RateBucket {
    Read,
    Write,
}

pub struct InMemoryRateLimiter {
    read_limit: usize,
    write_limit: usize,
    reads: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
    writes: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
}

impl InMemoryRateLimiter {
    pub fn new(read_limit_per_min: usize, write_limit_per_min: usize) -> Self {
        Self {
            read_limit: read_limit_per_min,
            write_limit: write_limit_per_min,
            reads: Mutex::new(HashMap::new()),
            writes: Mutex::new(HashMap::new()),
        }
    }

    /// Checks and records one request. Returns `Ok(())` if allowed, or `Err(retry_after_secs)` if limited.
    pub fn check(&self, ip: IpAddr, bucket: RateBucket) -> Result<(), u64> {
        let (map_mutex, limit) = match bucket {
            RateBucket::Read => (&self.reads, self.read_limit),
            RateBucket::Write => (&self.writes, self.write_limit),
        };
        let Ok(mut map) = map_mutex.lock() else {
            return Ok(());
        };
        let now = Instant::now();

        // Opportunistically prune stale entries so old IPs do not linger in RAM.
        if map.len() > 256 {
            map.retain(|_, q| {
                while q.front().is_some_and(|t| now.duration_since(*t) >= WINDOW) {
                    q.pop_front();
                }
                !q.is_empty()
            });
        }

        let queue = map.entry(ip).or_default();
        while queue
            .front()
            .is_some_and(|t| now.duration_since(*t) >= WINDOW)
        {
            queue.pop_front();
        }

        if queue.len() >= limit {
            let retry_after = queue
                .front()
                .map(|oldest| {
                    WINDOW
                        .saturating_sub(now.duration_since(*oldest))
                        .as_secs()
                        .max(1)
                })
                .unwrap_or(60);
            return Err(retry_after);
        }

        queue.push_back(now);
        Ok(())
    }
}
