//! Bounded caches for chat pictures: [`Lru`] in memory (by decoded size)
//! and [`DiskCache`] for the downloaded files
//! (`%APPDATA%\Onyxcast\cache\emotes` in the app).

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// A map that forgets its least recently used entries once their costs
/// together pass a budget. The entry used last is always kept, however
/// large.
pub struct Lru<V> {
    entries: HashMap<String, Slot<V>>,
    /// Use order: tick to key, oldest first.
    order: BTreeMap<u64, String>,
    tick: u64,
    total: u64,
    budget: u64,
}

struct Slot<V> {
    value: V,
    cost: u64,
    tick: u64,
}

impl<V> Lru<V> {
    pub fn new(budget: u64) -> Self {
        Self {
            entries: HashMap::new(),
            order: BTreeMap::new(),
            tick: 0,
            total: 0,
            budget,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The costs of all entries together.
    pub fn total(&self) -> u64 {
        self.total
    }

    fn touch(&mut self, key: &str) {
        self.tick += 1;
        let tick = self.tick;
        if let Some(slot) = self.entries.get_mut(key) {
            self.order.remove(&slot.tick);
            slot.tick = tick;
            self.order.insert(tick, key.to_owned());
        }
    }

    /// The entry, marked as just used.
    pub fn get(&mut self, key: &str) -> Option<&V> {
        if !self.entries.contains_key(key) {
            return None;
        }
        self.touch(key);
        self.entries.get(key).map(|slot| &slot.value)
    }

    /// Every entry, in no particular order.
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.values().map(|slot| &slot.value)
    }

    /// The entry, without changing the use order.
    pub fn peek(&self, key: &str) -> Option<&V> {
        self.entries.get(key).map(|slot| &slot.value)
    }

    /// Adds or replaces an entry and forgets old ones over the budget.
    pub fn insert(&mut self, key: &str, value: V, cost: u64) {
        self.remove(key);
        self.tick += 1;
        self.entries.insert(
            key.to_owned(),
            Slot {
                value,
                cost,
                tick: self.tick,
            },
        );
        self.order.insert(self.tick, key.to_owned());
        self.total += cost;
        self.evict();
    }

    /// Changes an entry's cost (e.g. once its picture is decoded).
    pub fn set_cost(&mut self, key: &str, cost: u64) {
        if let Some(slot) = self.entries.get_mut(key) {
            self.total = self.total - slot.cost + cost;
            slot.cost = cost;
            self.evict();
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<V> {
        let slot = self.entries.remove(key)?;
        self.order.remove(&slot.tick);
        self.total -= slot.cost;
        Some(slot.value)
    }

    fn evict(&mut self) {
        while self.total > self.budget && self.entries.len() > 1 {
            let Some((_, key)) = self.order.pop_first() else {
                return;
            };
            if let Some(slot) = self.entries.remove(&key) {
                self.total -= slot.cost;
            }
        }
    }
}

/// Downloaded files by URL in one folder, at most `budget` bytes: the
/// files used longest ago go first. Reading a file marks it as used.
pub struct DiskCache {
    dir: PathBuf,
    budget: u64,
    /// The folder's size, counted on first use.
    total: Mutex<Option<u64>>,
}

impl DiskCache {
    pub fn new(dir: PathBuf, budget: u64) -> Self {
        Self {
            dir,
            budget,
            total: Mutex::new(None),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file for `url`: a hash, so the name says nothing about it.
    fn path(&self, url: &str) -> PathBuf {
        self.dir.join(format!("{:016x}.img", fnv1a(url.as_bytes())))
    }

    /// The bytes stored for `url`, if any.
    pub fn read(&self, url: &str) -> Option<Vec<u8>> {
        let path = self.path(url);
        let bytes = fs::read(&path).ok()?;
        // Marks it as used; failing only makes it go sooner.
        if let Ok(file) = File::options().write(true).open(&path) {
            let _ = file.set_modified(SystemTime::now());
        }
        Some(bytes)
    }

    /// Stores `bytes` for `url`, then deletes old files over the budget.
    pub fn write(&self, url: &str, bytes: &[u8]) {
        if fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let path = self.path(url);
        let temp = path.with_extension("part");
        let written = File::create(&temp)
            .and_then(|mut file| file.write_all(bytes))
            .and_then(|()| fs::rename(&temp, &path));
        if let Err(err) = written {
            log::debug!("emote cache: cannot write a file: {err}");
            let _ = fs::remove_file(&temp);
            return;
        }
        let Ok(mut total) = self.total.lock() else {
            return;
        };
        match &mut *total {
            Some(total) => *total += bytes.len() as u64,
            None => *total = Some(self.scan().iter().map(|f| f.1).sum()),
        }
        if total.is_some_and(|t| t > self.budget) {
            *total = Some(self.trim());
        }
    }

    /// The cached files: path, size and when last used.
    fn scan(&self) -> Vec<(PathBuf, u64, SystemTime)> {
        let Ok(dir) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        dir.flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "img"))
            .filter_map(|e| {
                let meta = e.metadata().ok()?;
                let used = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                Some((e.path(), meta.len(), used))
            })
            .collect()
    }

    /// Deletes the files used longest ago until 90 % of the budget is
    /// left; returns the new size.
    fn trim(&self) -> u64 {
        let mut files = self.scan();
        files.sort_by_key(|f| f.2);
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        let target = self.budget / 10 * 9;
        for (path, size, _) in files {
            if total <= target {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                total -= size;
            }
        }
        total
    }
}

/// FNV-1a, 64 bits: stable across Rust versions, unlike `DefaultHasher`.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn lru_forgets_the_least_recently_used() {
        let mut lru = Lru::new(10);
        lru.insert("a", 1, 4);
        lru.insert("b", 2, 4);
        // Using "a" makes "b" the oldest.
        assert_eq!(lru.get("a"), Some(&1));
        lru.insert("c", 3, 4);
        assert_eq!(
            (lru.peek("a"), lru.peek("b"), lru.peek("c")),
            (Some(&1), None, Some(&3))
        );
        assert_eq!(lru.total(), 8);
        // A cost found later counts too.
        lru.insert("d", 4, 0);
        lru.set_cost("d", 5);
        assert_eq!(lru.peek("a"), None);
        assert_eq!((lru.len(), lru.total()), (2, 9));
        // The newest stays even when it alone is over the budget.
        lru.insert("huge", 5, 50);
        assert_eq!((lru.len(), lru.total()), (1, 50));
        assert_eq!(lru.remove("huge"), Some(5));
        assert!(lru.is_empty());
        assert_eq!(lru.total(), 0);
    }

    #[test]
    fn disk_cache_round_trip_and_eviction() {
        let dir =
            std::env::temp_dir().join(format!("onyxcast-emote-cache-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cache = DiskCache::new(dir.clone(), 250);
        assert_eq!(cache.read("https://x/1"), None);
        cache.write("https://x/1", &[1; 100]);
        cache.write("https://x/2", &[2; 100]);
        assert_eq!(cache.read("https://x/1").as_deref(), Some(&[1u8; 100][..]));
        // File names don't give the URL away.
        let names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names
                .iter()
                .all(|n| n.ends_with(".img") && !n.contains('x'))
        );
        // "1" was used last: "2" goes once the budget is passed.
        let old = SystemTime::now() - Duration::from_secs(3600);
        File::options()
            .write(true)
            .open(cache.path("https://x/2"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        cache.write("https://x/3", &[3; 100]);
        assert_eq!(cache.read("https://x/2"), None);
        assert!(cache.read("https://x/1").is_some());
        assert!(cache.read("https://x/3").is_some());
        let size: u64 = cache.scan().iter().map(|f| f.1).sum();
        assert!(size <= 250, "{size}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stable_hash() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }
}
