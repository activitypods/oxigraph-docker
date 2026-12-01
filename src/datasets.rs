use crate::config::Config;
use oxigraph::store::{StorageError, Store, StoreOptions};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

/// One RocksDB store per dataset, opened on demand and closed when idle.
///
/// A store is only closed when no request holds it anymore, since RocksDB refuses to open a
/// directory that is still locked by the same process.
pub struct Datasets {
    dir: PathBuf,
    flush_after: Duration,
    close_after: Duration,
    max_open: usize,
    max_open_files: u32,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    open: HashMap<String, Entry>,
    deleting: HashSet<String>,
}

struct Entry {
    store: Arc<Store>,
    last_used: Instant,
    flushed: bool,
}

pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

impl Datasets {
    pub fn new(config: &Config) -> io::Result<Self> {
        let dir = config.base.join("databases");
        fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            flush_after: Duration::from_secs(config.flush_after),
            close_after: Duration::from_secs(config.close_after),
            max_open: config.max_open_datasets.max(1),
            max_open_files: config.max_open_files,
            state: Mutex::default(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn open_store(&self, name: &str) -> Result<Arc<Store>, StorageError> {
        let options = StoreOptions::default().with_max_open_files(self.max_open_files);
        Ok(Arc::new(Store::open_with_options(self.path(name), options)?))
    }

    pub fn exists(&self, name: &str) -> bool {
        is_valid_name(name) && !self.lock().deleting.contains(name) && self.path(name).is_dir()
    }

    pub fn list(&self) -> io::Result<Vec<String>> {
        let deleting = self.lock().deleting.clone();
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            if let Ok(name) = entry.file_name().into_string() {
                if is_valid_name(&name) && !deleting.contains(&name) {
                    names.push(name);
                }
            }
        }
        names.sort();
        Ok(names)
    }

    pub fn open_count(&self) -> usize {
        self.lock().open.len()
    }

    pub fn get(&self, name: &str) -> Result<Option<Arc<Store>>, StorageError> {
        if !is_valid_name(name) {
            return Ok(None);
        }
        let mut state = self.lock();
        if state.deleting.contains(name) {
            return Ok(None);
        }
        if let Some(entry) = state.open.get_mut(name) {
            entry.last_used = Instant::now();
            entry.flushed = false;
            return Ok(Some(Arc::clone(&entry.store)));
        }
        if !self.path(name).is_dir() {
            return Ok(None);
        }
        let store = self.open_store(name)?;
        self.insert(&mut state, name, Arc::clone(&store));
        Ok(Some(store))
    }

    /// Returns false if the dataset already exists
    pub fn create(&self, name: &str) -> Result<bool, StorageError> {
        let mut state = self.lock();
        if state.deleting.contains(name) || self.path(name).exists() {
            return Ok(false);
        }
        fs::create_dir_all(self.path(name))?;
        let store = self.open_store(name)?;
        self.insert(&mut state, name, store);
        Ok(true)
    }

    fn insert(&self, state: &mut State, name: &str, store: Arc<Store>) {
        state.open.insert(
            name.to_owned(),
            Entry {
                store,
                last_used: Instant::now(),
                flushed: false,
            },
        );
        if state.open.len() > self.max_open {
            let mut idle = state
                .open
                .iter()
                .filter(|(n, e)| n.as_str() != name && Arc::strong_count(&e.store) == 1)
                .map(|(n, e)| (e.last_used, n.clone()))
                .collect::<Vec<_>>();
            idle.sort();
            let excess = state.open.len() - self.max_open;
            for (_, n) in idle.into_iter().take(excess) {
                state.open.remove(&n);
            }
        }
    }

    /// Returns false if the dataset doesn't exist
    pub fn delete(&self, name: &str) -> io::Result<bool> {
        let entry = {
            let mut state = self.lock();
            if !is_valid_name(name) || state.deleting.contains(name) || !self.path(name).is_dir()
            {
                return Ok(false);
            }
            state.deleting.insert(name.to_owned());
            state.open.remove(name)
        };
        if let Some(entry) = entry {
            let started = Instant::now();
            while Arc::strong_count(&entry.store) > 1 && started.elapsed() < Duration::from_secs(60)
            {
                thread::sleep(Duration::from_millis(50));
            }
        }
        let result = fs::remove_dir_all(self.path(name));
        self.lock().deleting.remove(name);
        result.map(|()| true)
    }

    pub fn maintenance(&self) {
        let to_flush = {
            let mut state = self.lock();
            let to_close = state
                .open
                .iter()
                .filter(|(_, e)| {
                    e.last_used.elapsed() >= self.close_after && Arc::strong_count(&e.store) == 1
                })
                .map(|(n, _)| n.clone())
                .collect::<Vec<_>>();
            for name in to_close {
                state.open.remove(&name);
            }
            state
                .open
                .iter_mut()
                .filter(|(_, e)| !e.flushed && e.last_used.elapsed() >= self.flush_after)
                .map(|(n, e)| {
                    e.flushed = true;
                    (n.clone(), Arc::clone(&e.store))
                })
                .collect::<Vec<_>>()
        };
        for (name, store) in to_flush {
            if let Err(e) = store.flush() {
                eprintln!("Failed to flush dataset {name}: {e}");
            }
        }
    }
}
