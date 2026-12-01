use crate::App;
use chrono::{SecondsFormat, Utc};
use flate2::Compression;
use flate2::write::GzEncoder;
use oxigraph::io::RdfFormat;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::sync::{Arc, Mutex};
use std::thread;

/// Asynchronous tasks, mimicking Fuseki's `/$/tasks` API
#[derive(Default)]
pub struct Tasks(Mutex<TasksState>);

#[derive(Default)]
struct TasksState {
    next_id: u64,
    tasks: BTreeMap<u64, Task>,
}

struct Task {
    kind: &'static str,
    dataset: String,
    started: String,
    finished: Option<String>,
    success: Option<bool>,
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

impl Tasks {
    fn start(&self, kind: &'static str, dataset: &str) -> u64 {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.next_id += 1;
        let id = state.next_id;
        state.tasks.insert(
            id,
            Task {
                kind,
                dataset: dataset.to_owned(),
                started: now(),
                finished: None,
                success: None,
            },
        );
        // Keep only the last 1000 tasks
        while state.tasks.len() > 1000 {
            state.tasks.pop_first();
        }
        id
    }

    fn finish(&self, id: u64, success: bool) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(task) = state.tasks.get_mut(&id) {
            task.finished = Some(now());
            task.success = Some(success);
        }
    }

    pub fn get(&self, id: u64) -> Option<Value> {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.tasks.get(&id).map(|t| to_json(id, t))
    }

    pub fn list(&self) -> Value {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        Value::Array(state.tasks.iter().map(|(id, t)| to_json(*id, t)).collect())
    }
}

fn to_json(id: u64, task: &Task) -> Value {
    let mut value = json!({
        "task": task.kind,
        "taskId": id.to_string(),
        "dataset": format!("/{}", task.dataset),
        "started": task.started,
    });
    if let Some(finished) = &task.finished {
        value["finished"] = json!(finished);
    }
    if let Some(success) = task.success {
        value["success"] = json!(success);
    }
    value
}

/// Dumps the dataset to `backups/<dataset>_<yyyy-MM-dd_HH-mm-ss>.nq.gz`, like Fuseki
pub fn start(app: &Arc<App>, dataset: &str) -> Result<u64, String> {
    let store = app
        .datasets
        .get(dataset)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Unknown dataset {dataset}"))?;
    let dir = app.config.base.join("backups");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let id = app.tasks.start("Backup", dataset);
    let file_name = format!("{dataset}_{}.nq.gz", Utc::now().format("%Y-%m-%d_%H-%M-%S"));
    let app = Arc::clone(app);
    let dataset = dataset.to_owned();
    thread::Builder::new()
        .name(format!("backup {dataset}"))
        .spawn(move || {
            let path = dir.join(&file_name);
            let tmp = dir.join(format!("{file_name}.tmp"));
            let result = (|| -> Result<(), Box<dyn std::error::Error>> {
                let mut writer = GzEncoder::new(BufWriter::new(File::create(&tmp)?), Compression::default());
                store.dump_to_writer(RdfFormat::NQuads, &mut writer)?;
                writer.finish()?.flush()?;
                fs::rename(&tmp, &path)?;
                Ok(())
            })();
            if let Err(e) = &result {
                eprintln!("Backup of dataset {dataset} failed: {e}");
                let _ = fs::remove_file(&tmp);
            }
            app.tasks.finish(id, result.is_ok());
        })
        .map_err(|e| e.to_string())?;
    Ok(id)
}
