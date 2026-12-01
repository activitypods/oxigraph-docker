use std::env;
use std::path::PathBuf;
use std::str::FromStr;

pub struct Config {
    pub bind: String,
    pub base: PathBuf,
    pub user: String,
    pub password: Option<String>,
    /// Seconds without request after which a dataset memtables are flushed
    pub flush_after: u64,
    /// Seconds without request after which a dataset is closed
    pub close_after: u64,
    pub max_open_datasets: usize,
    pub max_open_files: u32,
    pub write_buffer_size: usize,
    pub arena_block_size: usize,
    pub query_timeout: Option<u64>,
    pub http_timeout: u64,
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        Ok(Self {
            bind: var("BIND").unwrap_or_else(|| "0.0.0.0:3030".into()),
            base: PathBuf::from(var("DATA_DIR").unwrap_or_else(|| "/data".into())),
            user: var("ADMIN_USER").unwrap_or_else(|| "admin".into()),
            password: var("ADMIN_PASSWORD"),
            flush_after: parse("FLUSH_AFTER", 30)?,
            close_after: parse("CLOSE_AFTER", 300)?,
            max_open_datasets: parse("MAX_OPEN_DATASETS", 100)?,
            max_open_files: parse("MAX_OPEN_FILES_PER_DATASET", 64)?,
            write_buffer_size: parse("WRITE_BUFFER_SIZE", 4 << 20)?,
            arena_block_size: parse("ARENA_BLOCK_SIZE", 64 << 10)?,
            query_timeout: var("QUERY_TIMEOUT")
                .map(|v| v.parse().map_err(|_| format!("Invalid QUERY_TIMEOUT: {v}")))
                .transpose()?,
            http_timeout: parse("HTTP_TIMEOUT", 600)?,
        })
    }
}

fn var(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

fn parse<T: FromStr>(name: &str, default: T) -> Result<T, String> {
    match var(name) {
        Some(v) => v.parse().map_err(|_| format!("Invalid {name}: {v}")),
        None => Ok(default),
    }
}
