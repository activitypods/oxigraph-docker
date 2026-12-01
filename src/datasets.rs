use crate::config::Config;
use oxigraph::store::{StorageError, Store, StoreOptions};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

/// One RocksDB store per dataset, opened on demand and closed when idle.
///
/// Stores are opened and closed outside the global lock, since it takes tens of milliseconds.
/// Meanwhile the dataset is marked as busy, because RocksDB refuses to open a directory that is
/// still locked by the same process.
pub struct Datasets {
    dir: PathBuf,
    flush_after: Duration,
    close_after: Duration,
    max_open: usize,
    options: StoreOptions,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    open: HashMap<String, Entry>,
    busy: HashMap<String, Arc<Signal>>,
    deleting: HashSet<String>,
}

/// Updates of a dataset are serialized like with TDB2. Oxigraph transactions only read a snapshot, so
/// two concurrent `INSERT { ... } WHERE { OPTIONAL { ... } }` would both miss the other's changes.
pub struct Dataset {
    store: Store,
    writer: Mutex<()>,
}

impl Dataset {
    pub fn lock_writes(&self) -> MutexGuard<'_, ()> {
        self.writer.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Deref for Dataset {
    type Target = Store;

    fn deref(&self) -> &Store {
        &self.store
    }
}

struct Entry {
    store: Arc<Dataset>,
    last_used: Instant,
    flushed: bool,
}

type Closing = (String, Arc<Dataset>, Arc<Signal>);

#[derive(Default)]
struct Signal {
    done: Mutex<bool>,
    cv: Condvar,
}

impl Signal {
    fn wait(&self) {
        let mut done = self.done.lock().unwrap_or_else(|e| e.into_inner());
        while !*done {
            done = self.cv.wait(done).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn notify(&self) {
        *self.done.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.cv.notify_all();
    }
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
            options: StoreOptions::default()
                .with_max_open_files(config.max_open_files)
                .with_write_buffer_size(config.write_buffer_size)
                .with_arena_block_size(config.arena_block_size)
                .with_keep_log_file_num(1),
            state: Mutex::default(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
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

    pub fn get(&self, name: &str) -> Result<Option<Arc<Dataset>>, StorageError> {
        if !is_valid_name(name) {
            return Ok(None);
        }
        let signal = loop {
            let mut state = self.lock();
            if state.deleting.contains(name) {
                return Ok(None);
            }
            if let Some(entry) = state.open.get_mut(name) {
                entry.last_used = Instant::now();
                entry.flushed = false;
                return Ok(Some(Arc::clone(&entry.store)));
            }
            if let Some(signal) = state.busy.get(name).map(Arc::clone) {
                drop(state);
                signal.wait();
                continue;
            }
            if !self.path(name).is_dir() {
                return Ok(None);
            }
            break mark_busy(&mut state, name);
        };
        self.open(name, &signal)
    }

    /// Returns false if the dataset already exists
    pub fn create(&self, name: &str) -> Result<bool, StorageError> {
        let signal = {
            let mut state = self.lock();
            if state.deleting.contains(name)
                || state.busy.contains_key(name)
                || self.path(name).exists()
            {
                return Ok(false);
            }
            fs::create_dir_all(self.path(name))?;
            mark_busy(&mut state, name)
        };
        self.open(name, &signal)?;
        Ok(true)
    }

    fn open(&self, name: &str, signal: &Signal) -> Result<Option<Arc<Dataset>>, StorageError> {
        let result = Store::open_with_options(self.path(name), self.options.clone());
        let (result, evicted) = {
            let mut state = self.lock();
            state.busy.remove(name);
            match result {
                Ok(store) if !state.deleting.contains(name) => {
                    let store = Arc::new(Dataset {
                        store,
                        writer: Mutex::new(()),
                    });
                    state.open.insert(
                        name.to_owned(),
                        Entry {
                            store: Arc::clone(&store),
                            last_used: Instant::now(),
                            flushed: false,
                        },
                    );
                    let evicted = self.take_excess(&mut state);
                    (Ok(Some(store)), evicted)
                }
                Ok(_) => (Ok(None), Vec::new()),
                Err(e) => (Err(e), Vec::new()),
            }
        };
        signal.notify();
        self.close(evicted);
        result
    }

    fn take_excess(&self, state: &mut State) -> Vec<Closing> {
        if state.open.len() <= self.max_open {
            return Vec::new();
        }
        let mut idle = state
            .open
            .iter()
            .filter(|(_, e)| Arc::strong_count(&e.store) == 1)
            .map(|(n, e)| (e.last_used, n.clone()))
            .collect::<Vec<_>>();
        idle.sort();
        let excess = state.open.len() - self.max_open;
        idle.into_iter()
            .take(excess)
            .map(|(_, n)| take(state, n))
            .collect()
    }

    fn close(&self, closing: Vec<Closing>) {
        if closing.is_empty() {
            return;
        }
        let mut done = Vec::with_capacity(closing.len());
        for (name, store, signal) in closing {
            drop(store);
            done.push((name, signal));
        }
        {
            let mut state = self.lock();
            for (name, _) in &done {
                state.busy.remove(name);
            }
        }
        for (_, signal) in done {
            signal.notify();
        }
    }

    /// Returns false if the dataset doesn't exist
    pub fn delete(&self, name: &str) -> io::Result<bool> {
        let entry = loop {
            let mut state = self.lock();
            if !is_valid_name(name) || state.deleting.contains(name) || !self.path(name).is_dir()
            {
                return Ok(false);
            }
            if let Some(signal) = state.busy.get(name).map(Arc::clone) {
                drop(state);
                signal.wait();
                continue;
            }
            state.deleting.insert(name.to_owned());
            break state.open.remove(name);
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
        let (to_close, to_flush) = {
            let mut state = self.lock();
            let idle = state
                .open
                .iter()
                .filter(|(_, e)| {
                    e.last_used.elapsed() >= self.close_after && Arc::strong_count(&e.store) == 1
                })
                .map(|(n, _)| n.clone())
                .collect::<Vec<_>>();
            let to_close = idle
                .into_iter()
                .map(|n| take(&mut state, n))
                .collect::<Vec<_>>();
            let to_flush = state
                .open
                .iter_mut()
                .filter(|(_, e)| !e.flushed && e.last_used.elapsed() >= self.flush_after)
                .map(|(n, e)| {
                    e.flushed = true;
                    (n.clone(), Arc::clone(&e.store))
                })
                .collect::<Vec<_>>();
            (to_close, to_flush)
        };
        self.close(to_close);
        for (name, store) in to_flush {
            if let Err(e) = store.flush() {
                eprintln!("Failed to flush dataset {name}: {e}");
            }
        }
    }
}

fn mark_busy(state: &mut State, name: &str) -> Arc<Signal> {
    let signal = Arc::new(Signal::default());
    state.busy.insert(name.to_owned(), Arc::clone(&signal));
    signal
}

fn take(state: &mut State, name: String) -> Closing {
    let entry = state.open.remove(&name).unwrap();
    let signal = mark_busy(state, &name);
    (name, entry.store, signal)
}
