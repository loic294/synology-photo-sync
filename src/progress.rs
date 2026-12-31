use super::*;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Count {
    pub done: u64,
    pub total: Option<u64>,
}

#[derive(Default)]
pub struct Progress {
    pub received: HashMap<String, u64>,
    jobs: HashMap<String, [Option<Count>; 2]>,
    viewers: HashMap<String, BTreeSet<String>>,
    transfers: HashMap<String, VecDeque<(Instant, u64)>>,
    throughput: HashMap<String, Throughput>,
}

struct Throughput {
    start: Instant,
    last: Instant,
    bytes: u64,
    chunks: usize,
    batches: usize,
}

const WINDOW: Duration = Duration::from_secs(5);

impl Progress {
    // Use one wall clock for all concurrent files; summing per-file rates is misleading.
    pub fn checkpoint(&mut self, root: &str, started: Instant, bytes: u64, chunks: usize) {
        let window = Duration::from_secs(30);
        let empty = |start| Throughput {
            start,
            last: start,
            bytes: 0,
            chunks: 0,
            batches: 0,
        };
        let sample = self
            .throughput
            .entry(root.to_owned())
            .or_insert_with(|| empty(started));
        if started.saturating_duration_since(sample.last) >= window {
            *sample = empty(started);
        }
        sample.bytes += bytes;
        sample.chunks += chunks;
        sample.batches += 1;
        let now = Instant::now();
        sample.last = now;
        let elapsed = now.duration_since(sample.start);
        if elapsed >= window {
            info!(
                root,
                bytes = sample.bytes,
                chunks = sample.chunks,
                batches = sample.batches,
                elapsed_ms = elapsed.as_millis() as u64,
                mbps = sample.bytes as f64 * 8.0 / elapsed.as_micros() as f64,
                "Transfer throughput"
            );
            *sample = empty(now);
        }
    }

    pub fn record_transfer(&mut self, root: &str, bytes: u64, now: Instant) {
        let samples = self.transfers.entry(root.to_owned()).or_default();
        while samples
            .front()
            .is_some_and(|(t, _)| now.duration_since(*t) >= WINDOW)
        {
            samples.pop_front();
        }
        samples.push_back((now, bytes));
    }

    pub fn rate(&self, root: &str, now: Instant) -> (f64, Option<Instant>) {
        let mut samples = self
            .transfers
            .get(root)
            .into_iter()
            .flatten()
            .filter(|(t, _)| now.duration_since(*t) < WINDOW)
            .peekable();
        let expiry = samples.peek().map(|(t, _)| *t + WINDOW);
        let bytes: u64 = samples.map(|(_, n)| n).sum();
        (bytes as f64 / WINDOW.as_secs_f64(), expiry)
    }

    pub fn counts(&self, id: &str) -> Count {
        let Some(parts) = self.jobs.get(id) else {
            return Count::default();
        };
        Count {
            done: parts.iter().flatten().map(|part| part.done).sum(),
            total: parts
                .iter()
                .try_fold(0u64, |n, part| n.checked_add(part.as_ref()?.total?)),
        }
    }

    pub fn watched(&self) -> BTreeSet<String> {
        self.viewers.values().flatten().cloned().collect()
    }
}

// Only live jobs need counters. Their durable checkpoints remain in the queue.
pub struct Counter<'a> {
    app: &'a App,
    id: &'a str,
    side: usize,
    last: Option<Instant>,
    owner: bool,
}

impl<'a> Counter<'a> {
    pub fn new(app: &'a App, id: &'a str, side: usize) -> Self {
        let owner = if let std::collections::hash_map::Entry::Vacant(slot) =
            app.counts.lock().unwrap().jobs.entry(id.into())
        {
            slot.insert([None, None]);
            true
        } else {
            false
        };
        Self {
            app,
            id,
            side,
            last: None,
            owner,
        }
    }
    pub fn report(&mut self, done: u64, total: Option<u64>) {
        if total != Some(done)
            && self
                .last
                .is_some_and(|t| t.elapsed() < Duration::from_millis(180))
        {
            return;
        }
        self.last = Some(Instant::now());
        update(self.app, self.id, self.side, Count { done, total });
    }
}
impl Drop for Counter<'_> {
    fn drop(&mut self) {
        if self.owner {
            self.app.counts.lock().unwrap().jobs.remove(self.id);
        }
    }
}

pub fn update(app: &App, id: &str, side: usize, count: Count) {
    let mut progress = app.counts.lock().unwrap();
    if let Some(parts) = progress.jobs.get_mut(id) {
        if parts[side].is_some_and(|old| old.done > count.done || old.total == Some(old.done)) {
            return;
        }
        parts[side] = Some(count);
        app.progress(&format!("count:{id}"));
    }
}

pub fn local_counts(app: &App, side: usize, ids: &BTreeSet<String>) -> HashMap<String, Count> {
    let progress = app.counts.lock().unwrap();
    ids.iter()
        .filter_map(|id| Some((id.clone(), progress.jobs.get(id)?[side]?)))
        .collect()
}

pub struct Subscription<'a> {
    app: &'a App,
    key: String,
    pub ids: BTreeSet<String>,
}
impl<'a> Subscription<'a> {
    pub fn new(app: &'a App) -> Self {
        Self {
            app,
            key: uid(),
            ids: BTreeSet::new(),
        }
    }
    pub fn set(&mut self, items: &Value) {
        let ids = items
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["status"] == "running")
            .filter_map(|row| row["id"].as_str().map(str::to_owned))
            .collect();
        if self.ids != ids {
            self.ids = ids;
            self.app
                .counts
                .lock()
                .unwrap()
                .viewers
                .insert(self.key.clone(), self.ids.clone());
            self.app.progress("watch-counts");
        }
    }
}
impl Drop for Subscription<'_> {
    fn drop(&mut self) {
        if self
            .app
            .counts
            .lock()
            .unwrap()
            .viewers
            .remove(&self.key)
            .is_some()
        {
            self.app.progress("watch-counts");
        }
    }
}
