use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicUsize, Ordering as AtomicOrdering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, anyhow, bail};
use futures_util::StreamExt;
use gtk::gio::prelude::FileExt;
use reqwest::{Client, StatusCode, header};
use serde::Serialize;
use tokio::{
    io::{AsyncSeekExt, AsyncWriteExt},
    sync::{Mutex as AsyncMutex, watch},
    task::JoinSet,
};
use tracing::{error, warn};
use url::Url;

use super::model::{DownloadInput, DownloadItem, DownloadSnapshot, DownloadStatus, DownloadTask};

const SERVER_BASE_URL: &str = "http://127.0.0.1:11470/";
const DOWNLOAD_SUBDIRECTORY: &str = "Stremio Downloads";
const SERIES_SUBDIRECTORY: &str = "Series";
const TASK_DATA_SUBDIRECTORY: &str = ".stremio-download-data";
const DEFAULT_MAX_ACTIVE_DOWNLOADS: usize = 3;
const MAX_ACTIVE_DOWNLOADS: usize = 8;
const MAX_RANGES: usize = 8;
const MIN_RANGES: usize = 4;

#[derive(Clone)]
pub struct DownloadManager {
    inner: Arc<Inner>,
}

struct Inner {
    state: Mutex<State>,
    location: RwLock<PathBuf>,
    state_file: PathBuf,
    server_base_url: Url,
    client: Client,
    max_active_downloads: AtomicUsize,
}

#[derive(Default)]
struct State {
    tasks: Vec<DownloadTask>,
    controls: HashMap<String, watch::Sender<bool>>,
    run_locks: HashMap<String, Arc<AsyncMutex<()>>>,
    progress: HashMap<String, Arc<Mutex<RuntimeProgress>>>,
}

#[derive(Default)]
struct RuntimeProgress {
    range_bytes: Vec<u64>,
    sampled_bytes: u64,
    speed: u64,
    last_sample: Option<Instant>,
    last_activity: Option<Instant>,
}

#[derive(Serialize)]
struct Persisted<'a> {
    version: u32,
    tasks: &'a [DownloadTask],
}

impl DownloadManager {
    pub fn new(state_file: PathBuf, configured_location: Option<PathBuf>) -> anyhow::Result<Self> {
        Self::new_with_server_base_url(
            state_file,
            configured_location,
            Url::parse(SERVER_BASE_URL)?,
        )
    }

    fn new_with_server_base_url(
        state_file: PathBuf,
        configured_location: Option<PathBuf>,
        server_base_url: Url,
    ) -> anyhow::Result<Self> {
        let base_location = if let Some(path) = configured_location {
            path.canonicalize()
                .context("Could not resolve the selected downloads location")?
        } else {
            let path = dirs::download_dir()
                .or_else(|| dirs::data_dir().map(|path| path.join("stremio")))
                .ok_or_else(|| anyhow!("Could not determine a downloads directory"))?;
            fs::create_dir_all(&path)
                .context("Could not create the default downloads directory")?;
            path.canonicalize()
                .context("Could not resolve the default downloads directory")?
        };
        let default_location = base_location.join(DOWNLOAD_SUBDIRECTORY);
        let tasks = load_tasks(&state_file).unwrap_or_else(|error| {
            warn!(%error, "Could not load persistent downloads");
            Vec::new()
        });

        let client = Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .build()
            .context("Could not create the local streaming-server client")?;

        let mut state = State {
            tasks,
            ..State::default()
        };

        for task in &mut state.tasks {
            match task.status {
                DownloadStatus::Downloading | DownloadStatus::Queued => {
                    task.status = DownloadStatus::Queued;
                    task.speed = 0;
                }
                DownloadStatus::Completed => {
                    if completed_file_path(task).is_none() {
                        task.status = DownloadStatus::Failed;
                        task.error = Some("The completed file is missing or unsafe".into());
                        task.file_path = None;
                    }
                }
                DownloadStatus::Paused | DownloadStatus::Failed => task.speed = 0,
            }
        }

        let manager = Self {
            inner: Arc::new(Inner {
                state: Mutex::new(state),
                location: RwLock::new(default_location),
                state_file,
                server_base_url,
                client,
                max_active_downloads: AtomicUsize::new(DEFAULT_MAX_ACTIVE_DOWNLOADS),
            }),
        };

        manager.persist();
        Ok(manager)
    }

    pub fn recover(&self) {
        self.start_queued();
    }

    pub fn location(&self) -> PathBuf {
        self.inner
            .location
            .read()
            .expect("download location lock poisoned")
            .clone()
    }

    pub fn max_concurrent_downloads(&self) -> usize {
        self.inner
            .max_active_downloads
            .load(AtomicOrdering::Relaxed)
    }

    pub fn set_max_concurrent_downloads(&self, requested: usize) -> usize {
        let value = requested.clamp(1, MAX_ACTIVE_DOWNLOADS);
        self.inner
            .max_active_downloads
            .store(value, AtomicOrdering::Relaxed);
        self.start_queued();
        value
    }

    pub fn set_location(&self, path: &Path) -> anyhow::Result<PathBuf> {
        let canonical = path
            .canonicalize()
            .context("Could not resolve downloads location")?;
        let actual = canonical.join(DOWNLOAD_SUBDIRECTORY);
        *self
            .inner
            .location
            .write()
            .expect("download location lock poisoned") = actual;
        Ok(canonical)
    }

    pub fn add(&self, input: DownloadInput) -> anyhow::Result<DownloadTask> {
        let info_hash = input.info_hash.to_ascii_lowercase();
        if info_hash.len() != 40 || !info_hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            bail!("Invalid torrent info hash");
        }
        if input.file_idx < 0 {
            bail!("Invalid torrent file index");
        }

        let location = self.location();

        let mut state = self
            .inner
            .state
            .lock()
            .expect("download state lock poisoned");
        if let Some(existing) = state
            .tasks
            .iter()
            .find(|task| task.info_hash == info_hash && task.file_idx == input.file_idx as u32)
            .cloned()
        {
            if matches!(
                existing.status,
                DownloadStatus::Paused | DownloadStatus::Failed
            ) {
                drop(state);
                self.resume(&existing.id);
                return Ok(existing);
            }
            return Ok(existing);
        }

        let created_at = now_seconds();
        let sources = sanitize_sources(input.sources, &info_hash);
        let created_millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let id = format!("{}-{}-{created_millis}", &info_hash[..8], input.file_idx);
        let task_directory = location.join(TASK_DATA_SUBDIRECTORY).join(&id);
        fs::create_dir_all(&task_directory).context("Could not create task directory")?;

        let task = DownloadTask {
            id: id.clone(),
            info_hash,
            file_idx: input.file_idx as u32,
            sources,
            title: if input.title.trim().is_empty() {
                "Stremio Download".into()
            } else {
                input.title.trim().to_owned()
            },
            series_title: input.series_title,
            media_type: input.media_type,
            poster: input.poster,
            season: input.season,
            episode: input.episode,
            stream_name: input.stream_name,
            addon_name: input.addon_name,
            description: input.description,
            status: DownloadStatus::Queued,
            total: 0,
            downloaded: 0,
            speed: 0,
            playback_position: 0.0,
            file_name: None,
            file_path: None,
            task_directory: task_directory.to_string_lossy().into_owned(),
            range_count: 0,
            completed_ranges: Vec::new(),
            error: None,
            created_at,
        };

        state.tasks.push(task.clone());
        self.persist_locked(&state);
        drop(state);
        self.start_queued();
        Ok(task)
    }

    pub fn snapshot(&self) -> DownloadSnapshot {
        let (mut tasks, progress) = {
            let state = self
                .inner
                .state
                .lock()
                .expect("download state lock poisoned");
            let progress = state.progress.clone();
            (state.tasks.clone(), progress)
        };

        for task in &mut tasks {
            task.speed = if task.status == DownloadStatus::Downloading {
                progress
                    .get(&task.id)
                    .and_then(|progress| {
                        progress.lock().ok().map(|progress| {
                            if progress
                                .last_activity
                                .is_some_and(|last| last.elapsed() < Duration::from_secs(2))
                            {
                                progress.speed
                            } else {
                                0
                            }
                        })
                    })
                    .unwrap_or_default()
            } else {
                0
            };

            if task.status == DownloadStatus::Downloading {
                let transient = progress
                    .get(&task.id)
                    .and_then(|progress| {
                        progress
                            .lock()
                            .ok()
                            .map(|progress| progress.range_bytes.iter().sum::<u64>())
                    })
                    .unwrap_or_default();
                task.downloaded = task.downloaded.saturating_add(transient).min(task.total);
            }
        }

        let storage_used = tasks.iter().fold(0_u64, |used, task| {
            let task_directory = Path::new(&task.task_directory);
            let task_used = directory_size(task_directory);
            let completed_file_used = completed_file_path(task)
                .filter(|path| !path.starts_with(task_directory))
                .and_then(|path| fs::symlink_metadata(path).ok())
                .filter(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
                .map(|metadata| metadata.len())
                .unwrap_or_default();
            used.saturating_add(task_used)
                .saturating_add(completed_file_used)
        });
        let tasks = tasks
            .into_iter()
            .map(|task| DownloadItem {
                file_url: completed_file_path(&task)
                    .map(|path| gtk::gio::File::for_path(path).uri().to_string()),
                id: task.id,
                title: task.title,
                series_title: task.series_title,
                media_type: task.media_type,
                poster: task.poster,
                season: task.season,
                episode: task.episode,
                stream_name: task.stream_name,
                addon_name: task.addon_name,
                description: task.description,
                status: task.status,
                total: task.total,
                downloaded: task.downloaded,
                speed: task.speed,
                playback_position: task.playback_position,
                file_name: task.file_name,
                error: task.error,
            })
            .collect();
        let location = self.location();
        DownloadSnapshot {
            storage_used,
            available_bytes: available_space(&location),
            location: location.to_string_lossy().into_owned(),
            max_concurrent_downloads: self.max_concurrent_downloads(),
            tasks,
        }
    }

    pub fn playback_position(&self, id: &str) -> Option<f64> {
        let state = self
            .inner
            .state
            .lock()
            .expect("download state lock poisoned");
        state
            .tasks
            .iter()
            .find(|task| task.id == id && completed_file_path(task).is_some())
            .map(|task| task.playback_position)
    }

    pub fn record_playback_position(&self, id: &str, position: f64, force: bool) {
        if !position.is_finite() || position < 0.0 {
            return;
        }
        let mut state = self
            .inner
            .state
            .lock()
            .expect("download state lock poisoned");
        let Some(task) = state
            .tasks
            .iter_mut()
            .find(|task| task.id == id && task.status == DownloadStatus::Completed)
        else {
            return;
        };
        if !force && (task.playback_position - position).abs() < 5.0 {
            return;
        }
        task.playback_position = position;
        self.persist_locked(&state);
    }

    pub fn pause(&self, id: &str) {
        let mut state = self
            .inner
            .state
            .lock()
            .expect("download state lock poisoned");
        let Some(task) = state.tasks.iter_mut().find(|task| task.id == id) else {
            return;
        };
        if task.status != DownloadStatus::Downloading {
            return;
        }
        task.status = DownloadStatus::Paused;
        task.speed = 0;
        if let Some(control) = state.controls.get(id) {
            let _ = control.send(true);
        }
        self.persist_locked(&state);
    }

    pub fn resume(&self, id: &str) {
        {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("download state lock poisoned");
            let Some(task) = state.tasks.iter_mut().find(|task| task.id == id) else {
                return;
            };
            if !matches!(task.status, DownloadStatus::Paused | DownloadStatus::Failed) {
                return;
            }
            task.status = DownloadStatus::Queued;
            task.error = None;
            task.speed = 0;
            self.persist_locked(&state);
        }
        self.start_queued();
    }

    pub fn cancel(&self, id: &str) {
        let token = {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("download state lock poisoned");
            let Some(index) = state.tasks.iter().position(|task| task.id == id) else {
                return;
            };
            if let Some(control) = state.controls.get(id) {
                let _ = control.send(true);
            }
            let task = state.tasks.remove(index);
            state.progress.remove(id);
            state.controls.remove(id);
            self.persist_locked(&state);
            task
        };

        let task_directory = PathBuf::from(&token.task_directory);
        let output_file = managed_download_file_path(&token);
        self.remove_task_files_when_idle(id.to_owned(), task_directory, output_file);
        self.start_queued();
    }

    pub fn delete(&self, id: &str) {
        self.cancel(id);
    }

    fn start_queued(&self) {
        let mut state = self
            .inner
            .state
            .lock()
            .expect("download state lock poisoned");
        let active = state
            .tasks
            .iter()
            .filter(|task| task.status == DownloadStatus::Downloading)
            .count();
        let slots = self.max_concurrent_downloads().saturating_sub(active);
        if slots == 0 {
            return;
        }

        let queued_ids: Vec<String> = state
            .tasks
            .iter()
            .filter(|task| task.status == DownloadStatus::Queued)
            .take(slots)
            .map(|task| task.id.clone())
            .collect();
        let mut starts = Vec::new();
        for id in queued_ids {
            let Some(task) = state.tasks.iter_mut().find(|task| task.id == id) else {
                continue;
            };
            task.status = DownloadStatus::Downloading;
            task.error = None;
            task.speed = 0;
            let task = task.clone();
            let (control, receiver) = watch::channel(false);
            let progress = Arc::new(Mutex::new(RuntimeProgress::default()));
            state.controls.insert(task.id.clone(), control.clone());
            state.progress.insert(task.id.clone(), progress);
            let run_lock = state
                .run_locks
                .entry(task.id.clone())
                .or_insert_with(|| Arc::new(AsyncMutex::new(())))
                .clone();
            starts.push((task, receiver, control, run_lock));
        }
        self.persist_locked(&state);
        drop(state);

        for (task, receiver, sender, run_lock) in starts {
            let inner = self.inner.clone();
            tokio::spawn(async move {
                let _guard = run_lock.lock().await;
                let id = task.id.clone();
                let manager = DownloadManager { inner };
                if let Err(error) = manager.run_task(task, receiver, sender).await {
                    let message = format!("{error:#}");
                    error!(task_id = %id, error = %message, "Persistent download failed");
                    manager.mark_failed(&id, message);
                }
                manager.finish_run(&id);
                manager.start_queued();
            });
        }
    }

    async fn run_task(
        &self,
        mut task: DownloadTask,
        mut control: watch::Receiver<bool>,
        cancel_sender: watch::Sender<bool>,
    ) -> anyhow::Result<()> {
        if is_cancelled(&control) {
            return Ok(());
        }

        let task_directory = safe_task_directory(&task.id, Path::new(&task.task_directory))
            .ok_or_else(|| anyhow!("Download task folder is unavailable or unsafe"))?;
        fs::create_dir_all(&task_directory).context("Could not create the download task folder")?;
        task.task_directory = task_directory.to_string_lossy().into_owned();

        let url = torrent_file_url(
            &self.inner.server_base_url,
            &task.info_hash,
            task.file_idx,
            &task.sources,
        )?;
        let head_request = self.inner.client.head(url.clone());
        let head = tokio::select! {
            _ = wait_for_cancelled(&mut control) => return Ok(()),
            response = head_request.send() => response
                .context("Could not inspect the torrent file on the local streaming server")?,
        };
        if !head.status().is_success() {
            bail!(
                "Streaming server returned {} while inspecting the file",
                head.status()
            );
        }
        let total = head
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|length| length.to_str().ok())
            .and_then(|length| length.parse::<u64>().ok())
            .filter(|size| *size > 0)
            .ok_or_else(|| anyhow!("Streaming server did not report a file size"))?;
        let source_file_name = response_file_name(&head, &task.title);
        task = self.reserve_output_path(&task.id, &source_file_name, false)?;
        let part_path = PathBuf::from(&task.task_directory).join("download.part");
        let mut final_path = PathBuf::from(
            task.file_path
                .as_deref()
                .ok_or_else(|| anyhow!("Could not reserve a path for the downloaded file"))?,
        );
        let mut file_name = task
            .file_name
            .clone()
            .ok_or_else(|| anyhow!("Could not name the downloaded file"))?;
        let range_count = range_count_for(total);
        let partial_is_resumable =
            tokio::fs::symlink_metadata(&part_path)
                .await
                .is_ok_and(|metadata| {
                    metadata.is_file()
                        && !metadata.file_type().is_symlink()
                        && metadata.len() == total
                });

        let saved_ranges_are_complete = task.file_name.as_deref() == Some(file_name.as_str())
            && task.total == total
            && task.range_count == range_count
            && task.completed_ranges.len() == range_count
            && task.completed_ranges.iter().all(|done| *done);
        let final_file_is_complete = saved_ranges_are_complete
            && tokio::fs::symlink_metadata(&final_path)
                .await
                .is_ok_and(|metadata| {
                    metadata.is_file()
                        && !metadata.file_type().is_symlink()
                        && metadata.len() == total
                });
        if final_file_is_complete {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("download state lock poisoned");
            if let Some(saved) = state.tasks.iter_mut().find(|saved| saved.id == task.id) {
                saved.status = DownloadStatus::Completed;
                saved.total = total;
                saved.downloaded = total;
                saved.speed = 0;
                saved.file_name = Some(file_name);
                saved.file_path = Some(final_path.to_string_lossy().into_owned());
                saved.completed_ranges = vec![true; range_count];
                saved.range_count = range_count;
                saved.error = None;
            }
            state.controls.remove(&task.id);
            state.progress.remove(&task.id);
            self.persist_locked(&state);
            return Ok(());
        }

        if tokio::fs::symlink_metadata(&final_path).await.is_ok() {
            task = self.reserve_output_path(&task.id, &source_file_name, true)?;
            final_path = PathBuf::from(task.file_path.as_deref().unwrap());
            file_name = task.file_name.clone().unwrap();
        }

        {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("download state lock poisoned");
            let Some(saved) = state.tasks.iter_mut().find(|saved| saved.id == task.id) else {
                return Ok(());
            };
            saved.task_directory = task.task_directory.clone();
            if saved.total != total || saved.range_count != range_count || !partial_is_resumable {
                saved.total = total;
                saved.downloaded = 0;
                saved.range_count = range_count;
                saved.completed_ranges = vec![false; range_count];
            } else if saved.completed_ranges.len() != range_count {
                saved.downloaded = 0;
                saved.completed_ranges = vec![false; range_count];
            }
            saved.file_name = Some(file_name.clone());
            saved.file_path = Some(final_path.to_string_lossy().into_owned());
            task = saved.clone();
            self.persist_locked(&state);
        }

        let mut file_options = tokio::fs::OpenOptions::new();
        file_options
            .create(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW);
        let file = file_options
            .open(&part_path)
            .await
            .context("Could not create the partial download file")?;
        file.set_len(total)
            .await
            .context("Could not reserve space for the download")?;
        drop(file);

        let completed = task.completed_ranges.clone();
        let mut workers = JoinSet::new();
        for range_index in 0..range_count {
            if completed.get(range_index).copied().unwrap_or(false) {
                continue;
            }
            let start = total * range_index as u64 / range_count as u64;
            let end_exclusive = total * (range_index as u64 + 1) / range_count as u64;
            if start >= end_exclusive {
                continue;
            }
            let worker = RangeWorker {
                task_id: task.id.clone(),
                range_index,
                start,
                end: end_exclusive - 1,
                total,
                url: url.clone(),
                part_path: part_path.clone(),
                client: self.inner.client.clone(),
                inner: self.inner.clone(),
                control: control.clone(),
            };
            workers.spawn(async move { worker.run().await });
        }

        while let Some(result) = workers.join_next().await {
            match result {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    let _ = cancel_sender.send(true);
                    while workers.join_next().await.is_some() {}
                    return Err(error);
                }
                Err(error) => {
                    let _ = cancel_sender.send(true);
                    while workers.join_next().await.is_some() {}
                    return Err(anyhow!("Download worker failed: {error}"));
                }
            }
        }

        if is_cancelled(&control) {
            return Ok(());
        }

        let completed = {
            let state = self
                .inner
                .state
                .lock()
                .expect("download state lock poisoned");
            state
                .tasks
                .iter()
                .find(|saved| saved.id == task.id)
                .is_some_and(|saved| saved.completed_ranges.iter().all(|done| *done))
        };
        if !completed {
            bail!("Download ended before all ranges completed");
        }

        ensure_output_parent(&task, &final_path)?;
        loop {
            match finalize_file_no_replace(&part_path, &final_path).await {
                Ok(()) => break,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    task = self.reserve_output_path(&task.id, &source_file_name, true)?;
                    final_path = PathBuf::from(task.file_path.as_deref().unwrap());
                    file_name = task.file_name.clone().unwrap();
                    ensure_output_parent(&task, &final_path)?;
                }
                Err(error) => {
                    return Err(error).context("Could not finalize the downloaded file");
                }
            }
        }
        if let Err(error) = tokio::fs::remove_file(&part_path).await {
            warn!(%error, path = %part_path.display(), "Could not remove the completed partial file");
        }

        {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("download state lock poisoned");
            if let Some(saved) = state.tasks.iter_mut().find(|saved| saved.id == task.id) {
                saved.status = DownloadStatus::Completed;
                saved.downloaded = saved.total;
                saved.speed = 0;
                saved.file_name = Some(file_name);
                saved.file_path = Some(final_path.to_string_lossy().into_owned());
                saved.error = None;
            }
            state.progress.remove(&task.id);
            state.controls.remove(&task.id);
            self.persist_locked(&state);
        }
        Ok(())
    }

    fn mark_failed(&self, id: &str, message: String) {
        let mut state = self
            .inner
            .state
            .lock()
            .expect("download state lock poisoned");
        if let Some(task) = state.tasks.iter_mut().find(|task| task.id == id)
            && task.status == DownloadStatus::Downloading
        {
            task.status = DownloadStatus::Failed;
            task.error = Some(message);
            task.speed = 0;
            state.controls.remove(id);
            state.progress.remove(id);
            self.persist_locked(&state);
        }
    }

    fn reserve_output_path(
        &self,
        id: &str,
        source_file_name: &str,
        force_new: bool,
    ) -> anyhow::Result<DownloadTask> {
        let mut state = self
            .inner
            .state
            .lock()
            .expect("download state lock poisoned");
        let index = state
            .tasks
            .iter()
            .position(|task| task.id == id)
            .ok_or_else(|| anyhow!("Download task was removed"))?;
        let task = state.tasks[index].clone();

        if !force_new
            && let (Some(file_name), Some(path)) = (
                task.file_name.as_deref(),
                organized_download_file_path(&task),
            )
            && path.file_name().and_then(|name| name.to_str()) == Some(file_name)
            && !state.tasks.iter().any(|other| {
                other.id != id
                    && other.file_path.as_deref() == Some(path.to_string_lossy().as_ref())
            })
        {
            return Ok(task);
        }

        let (file_name, path) = allocate_output_path(&task, source_file_name, &state.tasks)?;
        let saved = &mut state.tasks[index];
        saved.file_name = Some(file_name);
        saved.file_path = Some(path.to_string_lossy().into_owned());
        let task = saved.clone();
        self.persist_locked(&state);
        Ok(task)
    }

    fn finish_run(&self, id: &str) {
        let mut state = self
            .inner
            .state
            .lock()
            .expect("download state lock poisoned");
        if !state
            .tasks
            .iter()
            .any(|task| task.id == id && task.status == DownloadStatus::Downloading)
        {
            state.controls.remove(id);
            state.progress.remove(id);
            state.run_locks.remove(id);
        }
    }

    fn mark_range_complete(&self, id: &str, range_index: usize, bytes: u64) {
        let mut state = self
            .inner
            .state
            .lock()
            .expect("download state lock poisoned");
        if let Some(task) = state.tasks.iter_mut().find(|task| task.id == id)
            && task.status == DownloadStatus::Downloading
            && !task
                .completed_ranges
                .get(range_index)
                .copied()
                .unwrap_or(false)
        {
            task.completed_ranges[range_index] = true;
            task.downloaded = task.downloaded.saturating_add(bytes).min(task.total);
            if let Some(progress) = state.progress.get(id)
                && let Ok(mut progress) = progress.lock()
                && range_index < progress.range_bytes.len()
            {
                progress.range_bytes[range_index] = 0;
            }
            self.persist_locked(&state);
        }
    }

    fn add_progress(&self, id: &str, range_index: usize, bytes: u64) {
        let state = self
            .inner
            .state
            .lock()
            .expect("download state lock poisoned");
        if let Some(progress) = state.progress.get(id)
            && let Ok(mut progress) = progress.lock()
        {
            if progress.range_bytes.len() <= range_index {
                progress.range_bytes.resize(range_index + 1, 0);
            }
            progress.range_bytes[range_index] =
                progress.range_bytes[range_index].saturating_add(bytes);
            progress.sampled_bytes = progress.sampled_bytes.saturating_add(bytes);
            let now = Instant::now();
            progress.last_activity = Some(now);
            if let Some(last) = progress.last_sample {
                let elapsed = now.duration_since(last);
                if elapsed >= Duration::from_millis(500) {
                    progress.speed = (progress.sampled_bytes as f64 / elapsed.as_secs_f64()) as u64;
                    progress.sampled_bytes = 0;
                    progress.last_sample = Some(now);
                }
            } else {
                progress.last_sample = Some(now);
            }
        }
    }

    fn persist(&self) {
        let state = self
            .inner
            .state
            .lock()
            .expect("download state lock poisoned");
        self.persist_locked(&state);
    }

    fn persist_locked(&self, state: &State) {
        let persisted = Persisted {
            version: 1,
            tasks: &state.tasks,
        };
        let Ok(bytes) = serde_json::to_vec_pretty(&persisted) else {
            error!("Could not serialize downloads state");
            return;
        };
        if let Err(error) = atomic_write(&self.inner.state_file, &bytes) {
            error!(%error, "Could not persist downloads state");
        }
    }

    fn remove_task_files_when_idle(
        &self,
        id: String,
        task_directory: PathBuf,
        output_file: Option<PathBuf>,
    ) {
        let Some(task_directory) = safe_task_directory(&id, &task_directory) else {
            warn!(task_id = %id, "Refusing to remove download data outside its task directory");
            return;
        };
        let inner = self.inner.clone();
        let run_lock = {
            let state = inner.state.lock().expect("download state lock poisoned");
            state.run_locks.get(&id).cloned()
        };
        if let Some(run_lock) = run_lock {
            tokio::spawn(async move {
                let _guard = run_lock.lock().await;
                remove_download_data(&task_directory, output_file.as_deref());
                let manager = DownloadManager { inner };
                manager.start_queued();
            });
        } else {
            remove_download_data(&task_directory, output_file.as_deref());
        }
    }
}

struct RangeWorker {
    task_id: String,
    range_index: usize,
    start: u64,
    end: u64,
    total: u64,
    url: Url,
    part_path: PathBuf,
    client: Client,
    inner: Arc<Inner>,
    control: watch::Receiver<bool>,
}

impl RangeWorker {
    async fn run(mut self) -> anyhow::Result<()> {
        if is_cancelled(&self.control) {
            return Ok(());
        }

        let request = self
            .client
            .get(self.url.clone())
            .header(header::RANGE, format!("bytes={}-{}", self.start, self.end))
            .header("enginefs-prio", "-1");
        let response = tokio::select! {
            _ = wait_for_cancelled(&mut self.control) => return Ok(()),
            response = request.send() => response.with_context(|| {
                format!(
                    "Could not request torrent byte range {}-{} from {}",
                    self.start, self.end, self.url
                )
            })?,
        };
        if response.status() != StatusCode::PARTIAL_CONTENT {
            bail!(
                "Streaming server did not honor the range request ({})",
                response.status()
            );
        }
        let expected = self.end - self.start + 1;
        if response
            .content_length()
            .is_some_and(|length| length != expected)
        {
            bail!("Streaming server returned an unexpected range length");
        }
        validate_content_range(response.headers(), self.start, self.end, self.total)?;

        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .open(&self.part_path)
            .await
            .context("Could not open the partial download file")?;
        file.seek(std::io::SeekFrom::Start(self.start))
            .await
            .context("Could not seek to the torrent range")?;

        let mut body = response.bytes_stream();
        let mut received = 0_u64;
        loop {
            let next = tokio::select! {
                changed = self.control.changed() => {
                    if changed.is_err() || *self.control.borrow() {
                        return Ok(());
                    }
                    continue;
                }
                chunk = body.next() => chunk,
            };
            let Some(chunk) = next else {
                break;
            };
            let chunk = chunk.context("The streaming server interrupted a torrent range")?;
            if received.saturating_add(chunk.len() as u64) > expected {
                bail!("Streaming server returned too many bytes for a range");
            }
            file.write_all(&chunk)
                .await
                .context("Could not write a torrent range")?;
            received += chunk.len() as u64;
            DownloadManager {
                inner: self.inner.clone(),
            }
            .add_progress(&self.task_id, self.range_index, chunk.len() as u64);
        }

        if is_cancelled(&self.control) {
            return Ok(());
        }
        if received != expected {
            bail!("Streaming server ended a range before all bytes arrived");
        }
        file.flush()
            .await
            .context("Could not flush a torrent range")?;
        file.sync_data()
            .await
            .context("Could not sync a torrent range")?;
        DownloadManager { inner: self.inner }.mark_range_complete(
            &self.task_id,
            self.range_index,
            expected,
        );
        Ok(())
    }
}

fn load_tasks(path: &Path) -> anyhow::Result<Vec<DownloadTask>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let bytes = fs::read(path).context("Could not read downloads state")?;
    if let Ok(state) = serde_json::from_slice::<PersistedOwned>(&bytes) {
        return Ok(state.tasks);
    }
    serde_json::from_slice::<Vec<DownloadTask>>(&bytes)
        .context("Downloads state has an unknown format")
}

#[derive(serde::Deserialize)]
struct PersistedOwned {
    #[allow(dead_code)]
    version: u32,
    tasks: Vec<DownloadTask>,
}

fn completed_file_path(task: &DownloadTask) -> Option<PathBuf> {
    if task.status != DownloadStatus::Completed {
        return None;
    }
    let path = managed_download_file_path(task)?;
    let is_regular_file = fs::symlink_metadata(&path)
        .is_ok_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink());
    is_regular_file.then_some(path)
}

fn managed_download_file_path(task: &DownloadTask) -> Option<PathBuf> {
    let task_directory = safe_task_directory(&task.id, Path::new(&task.task_directory))?;
    let file_name = task.file_name.as_deref()?;
    if Path::new(file_name).file_name()?.to_str()? != file_name {
        return None;
    }
    let path = PathBuf::from(task.file_path.as_deref()?);
    if path.file_name()?.to_str()? != file_name {
        return None;
    }
    let parent = path.parent()?;
    let root = download_root(&task_directory)?;
    let expected_parent = output_directory(task, &root);
    (parent == expected_parent && output_parent_is_safe(task, &expected_parent, &root))
        .then_some(path)
}

fn organized_download_file_path(task: &DownloadTask) -> Option<PathBuf> {
    let path = managed_download_file_path(task)?;
    let task_directory = safe_task_directory(&task.id, Path::new(&task.task_directory))?;
    let root = download_root(&task_directory)?;
    (path.parent()? == output_directory(task, &root)).then_some(path)
}

fn allocate_output_path(
    task: &DownloadTask,
    source_file_name: &str,
    candidates: &[DownloadTask],
) -> anyhow::Result<(String, PathBuf)> {
    let task_directory = safe_task_directory(&task.id, Path::new(&task.task_directory))
        .ok_or_else(|| anyhow!("Download task folder is unavailable or unsafe"))?;
    let root =
        download_root(&task_directory).ok_or_else(|| anyhow!("Download folder has no parent"))?;
    let parent = output_directory(task, &root);
    if !output_parent_is_safe(task, &parent, &root) {
        bail!("The series download folder is unsafe");
    }

    let extension = safe_extension(source_file_name);
    for attempt in 0..128_u32 {
        let suffix = match attempt {
            0 => String::new(),
            1 => format!(
                " [{}-{}]",
                task.info_hash.get(..8).unwrap_or("download"),
                task.file_idx
            ),
            _ => format!(" [{}-{attempt}]", task.id),
        };
        let file_name = organized_file_name(task, &extension, &suffix);
        let candidate = parent.join(&file_name);
        let reserved_by_another_task = candidates.iter().any(|other| {
            other.id != task.id
                && other.file_path.as_deref() == Some(candidate.to_string_lossy().as_ref())
        });
        if reserved_by_another_task {
            continue;
        }
        match fs::symlink_metadata(&candidate) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((file_name, candidate));
            }
            Ok(_) => continue,
            Err(error) => return Err(error).context("Could not inspect the download destination"),
        }
    }
    bail!("Could not find an unused filename for this download")
}

fn output_directory(task: &DownloadTask, root: &Path) -> PathBuf {
    if task.media_type == "episode" || task.series_title.is_some() {
        let series = root.join(SERIES_SUBDIRECTORY).join(safe_component(
            task.series_title.as_deref().unwrap_or(&task.title),
            "Series",
            120,
        ));
        let season = match task.season {
            Some(0) => "Specials".to_owned(),
            Some(season) => format!("Season {:02}", season.max(0)),
            None => "Episodes".to_owned(),
        };
        series.join(season)
    } else {
        root.to_path_buf()
    }
}

fn output_parent_is_safe(task: &DownloadTask, parent: &Path, root: &Path) -> bool {
    if parent == root {
        return root.canonicalize().is_ok_and(|canonical| canonical == root);
    }
    if parent != output_directory(task, root) {
        return false;
    }
    let series = root.join(SERIES_SUBDIRECTORY);
    let show = series.join(safe_component(
        task.series_title.as_deref().unwrap_or(&task.title),
        "Series",
        120,
    ));
    for directory in [series, show, parent.to_path_buf()] {
        match fs::symlink_metadata(&directory) {
            Ok(metadata)
                if metadata.is_dir()
                    && !metadata.file_type().is_symlink()
                    && directory
                        .canonicalize()
                        .is_ok_and(|canonical| canonical == directory) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return true,
            _ => return false,
        }
    }
    true
}

fn organized_file_name(task: &DownloadTask, extension: &str, suffix: &str) -> String {
    let stem = if task.media_type == "episode" || task.series_title.is_some() {
        let episode = match (task.season, task.episode) {
            (Some(season), Some(episode)) => {
                format!("S{:02}E{:02} - ", season.max(0), episode.max(0))
            }
            _ => "Episode - ".to_owned(),
        };
        format!(
            "{episode}{}",
            safe_component(&task.title, "Untitled episode", 130)
        )
    } else {
        safe_component(&task.title, "Untitled movie", 150)
    };
    let stem = safe_component(&format!("{stem}{suffix}"), "Stremio Download", 190);
    format!("{stem}.{extension}")
}

fn safe_component(value: &str, fallback: &str, max_bytes: usize) -> String {
    let mut clean = String::new();
    let mut previous_space = false;
    for character in value.chars() {
        let character = if character.is_control()
            || matches!(
                character,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
            ) {
            ' '
        } else {
            character
        };
        if character.is_whitespace() {
            if !previous_space && !clean.is_empty() && clean.len() < max_bytes {
                clean.push(' ');
            }
            previous_space = true;
            continue;
        }
        if clean.len() + character.len_utf8() > max_bytes {
            break;
        }
        clean.push(character);
        previous_space = false;
    }
    let clean = clean.trim().trim_matches('.').trim().to_owned();
    if clean.is_empty() || clean == "." || clean == ".." {
        fallback.to_owned()
    } else {
        clean
    }
}

fn safe_extension(source_file_name: &str) -> String {
    Path::new(source_file_name)
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| {
            !extension.is_empty()
                && extension.len() <= 12
                && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "bin".into())
}

fn ensure_output_parent(task: &DownloadTask, path: &Path) -> anyhow::Result<()> {
    let task_directory = safe_task_directory(&task.id, Path::new(&task.task_directory))
        .ok_or_else(|| anyhow!("Download task folder is unavailable or unsafe"))?;
    let root =
        download_root(&task_directory).ok_or_else(|| anyhow!("Download folder has no parent"))?;
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("Download file has no parent directory"))?;
    if parent == root {
        return Ok(());
    }
    if parent != output_directory(task, &root) {
        bail!("Download destination is outside its metadata folder");
    }
    let series = root.join(SERIES_SUBDIRECTORY);
    let show = series.join(safe_component(
        task.series_title.as_deref().unwrap_or(&task.title),
        "Series",
        120,
    ));
    for directory in [series, show, parent.to_path_buf()] {
        match fs::create_dir(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("Could not create a series or season folder"),
        }
    }
    if !output_parent_is_safe(task, parent, &root) {
        bail!("The series download folder is unsafe");
    }
    Ok(())
}

async fn finalize_file_no_replace(source: &Path, destination: &Path) -> std::io::Result<()> {
    match tokio::fs::hard_link(source, destination).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Err(error),
        Err(_) => {
            let mut input = tokio::fs::File::open(source).await?;
            let mut output = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(destination)
                .await?;
            if let Err(error) = async {
                tokio::io::copy(&mut input, &mut output).await?;
                output.sync_all().await
            }
            .await
            {
                let _ = tokio::fs::remove_file(destination).await;
                return Err(error);
            }
            Ok(())
        }
    }
}

fn remove_download_data(task_directory: &Path, output_file: Option<&Path>) {
    let root = safe_task_directory(
        task_directory
            .file_name()
            .and_then(|id| id.to_str())
            .unwrap_or_default(),
        task_directory,
    )
    .and_then(|directory| download_root(&directory));
    if let Err(error) = fs::remove_dir_all(task_directory)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        warn!(%error, path = %task_directory.display(), "Could not remove cancelled download data");
    }
    if let Some(output_file) = output_file {
        let is_regular_file = fs::symlink_metadata(output_file)
            .is_ok_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink());
        if is_regular_file && let Err(error) = fs::remove_file(output_file) {
            warn!(%error, path = %output_file.display(), "Could not remove completed download file");
        }
        if let (Some(root), Some(parent)) = (root.as_deref(), output_file.parent()) {
            let mut directory = Some(parent);
            while let Some(path) = directory {
                if path == root || !path.starts_with(root) {
                    break;
                }
                match fs::remove_dir(path) {
                    Ok(()) => directory = path.parent(),
                    Err(error)
                        if error.kind() == std::io::ErrorKind::NotFound
                            || error.kind() == std::io::ErrorKind::DirectoryNotEmpty =>
                    {
                        break;
                    }
                    Err(error) => {
                        warn!(%error, path = %path.display(), "Could not remove empty series download folder");
                        break;
                    }
                }
            }
        }
    }
    if let Some(task_parent) = task_directory.parent()
        && task_parent.file_name().and_then(|name| name.to_str()) == Some(TASK_DATA_SUBDIRECTORY)
        && let Err(error) = fs::remove_dir(task_parent)
        && error.kind() != std::io::ErrorKind::NotFound
        && error.kind() != std::io::ErrorKind::DirectoryNotEmpty
    {
        warn!(%error, path = %task_parent.display(), "Could not remove empty download staging folder");
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("State path has no parent directory"))?;
    fs::create_dir_all(parent).context("Could not create downloads state directory")?;
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temporary)
        .context("Could not create temporary downloads state")?;
    file.write_all(bytes)
        .context("Could not write downloads state")?;
    file.sync_all().context("Could not sync downloads state")?;
    fs::rename(&temporary, path).context("Could not replace downloads state")
}

fn sanitize_sources(sources: Vec<String>, info_hash: &str) -> Vec<String> {
    let mut sources: Vec<String> = sources
        .into_iter()
        .filter_map(|source| {
            if let Some(tracker) = source.strip_prefix("tracker:") {
                return (tracker.starts_with("udp://")
                    || tracker.starts_with("http://")
                    || tracker.starts_with("https://")
                    || tracker.starts_with("wss://"))
                .then(|| tracker.to_owned());
            }
            source
                .strip_prefix("dht:")
                .filter(|hash| hash.eq_ignore_ascii_case(info_hash))
                .map(|_| format!("dht:{info_hash}"))
        })
        .collect();
    if !sources.is_empty() && !sources.iter().any(|source| source.starts_with("dht:")) {
        sources.push(format!("dht:{info_hash}"));
    }
    sources
}

fn torrent_file_url(
    server_base_url: &Url,
    info_hash: &str,
    file_idx: u32,
    trackers: &[String],
) -> anyhow::Result<Url> {
    let mut url = server_base_url
        .join(&format!("{info_hash}/{file_idx}"))
        .context("Could not construct a local torrent URL")?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("download", "1");
        for tracker in trackers {
            query.append_pair("tr", tracker);
        }
    }
    Ok(url)
}

fn response_file_name(response: &reqwest::Response, title: &str) -> String {
    let from_header = response
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .and_then(filename_from_content_disposition);
    let name = from_header.unwrap_or_else(|| format!("{title}.bin"));
    safe_file_name(&name)
}

fn filename_from_content_disposition(value: &str) -> Option<String> {
    let filename = value.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        key.eq_ignore_ascii_case("filename")
            .then(|| value.trim().trim_matches('"').to_owned())
    })?;
    Some(filename)
}

fn safe_file_name(value: &str) -> String {
    let base = Path::new(value)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("video.bin");
    let clean: String = base
        .chars()
        .filter(|character| !character.is_control() && !matches!(character, '/' | '\\' | ':'))
        .take(180)
        .collect();
    if clean.is_empty() || clean == "." || clean == ".." {
        "video.bin".into()
    } else {
        clean
    }
}

fn range_count_for(total: u64) -> usize {
    let target = (total / (16 * 1024 * 1024)).clamp(MIN_RANGES as u64, MAX_RANGES as u64);
    let target = target.min(total.max(1));
    target as usize
}

fn safe_task_directory(id: &str, path: &Path) -> Option<PathBuf> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        || path.file_name()?.to_str()? != id
    {
        return None;
    }
    let parent = path.parent()?;
    let (root, task_parent) = match parent.file_name()?.to_str()? {
        DOWNLOAD_SUBDIRECTORY => {
            let root = parent.canonicalize().ok()?;
            (root.clone(), root)
        }
        TASK_DATA_SUBDIRECTORY => {
            let root = parent.parent()?;
            if root.file_name()?.to_str()? != DOWNLOAD_SUBDIRECTORY {
                return None;
            }
            let root = root.canonicalize().ok()?;
            let expected_task_parent = root.join(TASK_DATA_SUBDIRECTORY);
            let metadata = fs::symlink_metadata(&expected_task_parent).ok()?;
            if !metadata.is_dir()
                || metadata.file_type().is_symlink()
                || expected_task_parent.canonicalize().ok()? != expected_task_parent
            {
                return None;
            }
            (root, expected_task_parent)
        }
        _ => return None,
    };
    if root.file_name()?.to_str()? != DOWNLOAD_SUBDIRECTORY {
        return None;
    }
    match fs::symlink_metadata(task_parent.join(id)) {
        Ok(metadata) if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() => {
            return None;
        }
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return None,
        _ => {}
    }
    Some(task_parent.join(id))
}

fn download_root(task_directory: &Path) -> Option<PathBuf> {
    let parent = task_directory.parent()?;
    match parent.file_name()?.to_str()? {
        DOWNLOAD_SUBDIRECTORY => parent.canonicalize().ok(),
        TASK_DATA_SUBDIRECTORY => {
            let root = parent.parent()?;
            (root.file_name()?.to_str()? == DOWNLOAD_SUBDIRECTORY)
                .then(|| root.canonicalize().ok())
                .flatten()
        }
        _ => None,
    }
}

fn validate_content_range(
    headers: &header::HeaderMap,
    start: u64,
    end: u64,
    total: u64,
) -> anyhow::Result<()> {
    let value = headers
        .get(header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| anyhow!("Streaming server omitted Content-Range"))?;
    let (span, actual_total) = value
        .strip_prefix("bytes ")
        .and_then(|value| value.split_once('/'))
        .ok_or_else(|| anyhow!("Streaming server returned an invalid Content-Range"))?;
    let (actual_start, actual_end) = span
        .split_once('-')
        .ok_or_else(|| anyhow!("Streaming server returned an invalid Content-Range"))?;
    if actual_start.parse::<u64>()? != start
        || actual_end.parse::<u64>()? != end
        || actual_total.parse::<u64>()? != total
    {
        bail!("Streaming server returned a different byte range");
    }
    Ok(())
}

fn is_cancelled(control: &watch::Receiver<bool>) -> bool {
    *control.borrow()
}

async fn wait_for_cancelled(control: &mut watch::Receiver<bool>) {
    loop {
        if is_cancelled(control) || control.changed().await.is_err() {
            return;
        }
    }
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn directory_size(path: &Path) -> u64 {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return 0;
    };
    if metadata.file_type().is_symlink() {
        return 0;
    }
    if metadata.is_file() {
        return metadata.len();
    }
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| directory_size(&entry.path()))
        .sum()
}

fn available_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;

    let mut current = Some(path);
    while let Some(current_path) = current {
        let path = std::ffi::CString::new(current_path.as_os_str().as_bytes()).ok()?;
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } == 0 {
            let stat = unsafe { stat.assume_init() };
            return Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64));
        }
        current = current_path.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        time::sleep,
    };

    async fn wait_for_status(
        manager: &DownloadManager,
        task_id: &str,
        status: DownloadStatus,
    ) -> DownloadItem {
        for _ in 0..500 {
            let item = manager
                .snapshot()
                .tasks
                .into_iter()
                .find(|item| item.id == task_id)
                .unwrap();
            if item.status == status {
                return item;
            }
            if item.status == DownloadStatus::Failed && status != DownloadStatus::Failed {
                panic!(
                    "download failed before reaching {status:?}: {:?}",
                    item.error
                );
            }
            sleep(Duration::from_millis(10)).await;
        }
        panic!("download did not reach {status:?}");
    }

    async fn handle_mock_request(
        mut stream: tokio::net::TcpStream,
        data: Arc<Vec<u8>>,
        range_requests: Arc<Mutex<HashMap<(String, u64), usize>>>,
        active_ranges: Arc<AtomicUsize>,
        max_active_ranges: Arc<AtomicUsize>,
    ) {
        let mut request = Vec::new();
        let mut chunk = [0_u8; 1024];
        loop {
            let Ok(read) = stream.read(&mut chunk).await else {
                return;
            };
            if read == 0 {
                return;
            }
            request.extend_from_slice(&chunk[..read]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        let request = String::from_utf8_lossy(&request);
        let request_line = request.lines().next().unwrap_or_default();
        let mut request_line_parts = request_line.split_whitespace();
        let method = request_line_parts.next().unwrap_or_default();
        let request_path = request_line_parts
            .next()
            .unwrap_or_default()
            .split('?')
            .next()
            .unwrap_or_default()
            .to_owned();
        if method == "HEAD" {
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Disposition: attachment; filename=\"mock-video.mp4\"\r\nConnection: close\r\n\r\n",
                data.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
            return;
        }

        let Some((start, end)) = request.lines().find_map(|line| {
            line.split_once(':')
                .filter(|(name, _)| name.eq_ignore_ascii_case("range"))
                .and_then(|(_, value)| value.trim().strip_prefix("bytes="))
                .and_then(|value| value.split_once('-'))
                .and_then(|(start, end)| {
                    Some((start.parse::<u64>().ok()?, end.parse::<u64>().ok()?))
                })
        }) else {
            let _ = stream
                .write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            return;
        };

        *range_requests
            .lock()
            .unwrap()
            .entry((request_path, start))
            .or_default() += 1;
        let active = active_ranges.fetch_add(1, Ordering::SeqCst) + 1;
        max_active_ranges.fetch_max(active, Ordering::SeqCst);

        let body = &data[start as usize..=end as usize];
        let response = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Disposition: attachment; filename=\"mock-video.mp4\"\r\nConnection: close\r\n\r\n",
            body.len(),
            data.len()
        );
        if stream.write_all(response.as_bytes()).await.is_ok() {
            for chunk in body.chunks(64 * 1024) {
                if stream.write_all(chunk).await.is_err() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        }
        active_ranges.fetch_sub(1, Ordering::SeqCst);
    }

    #[test]
    fn torrentio_sources_keep_trackers_and_the_matching_dht_source() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let sources = sanitize_sources(
            vec![
                "tracker:udp://tracker.example:80/announce".into(),
                format!("dht:{hash}"),
                "dht:ffffffffffffffffffffffffffffffffffffffff".into(),
                "tracker:file:///etc/passwd".into(),
            ],
            hash,
        );

        assert_eq!(
            sources,
            vec![
                "udp://tracker.example:80/announce".to_string(),
                format!("dht:{hash}"),
            ]
        );
    }

    #[test]
    fn range_count_is_bounded_and_never_exceeds_tiny_files() {
        assert_eq!(range_count_for(1), 1);
        assert_eq!(range_count_for(3), 3);
        assert_eq!(range_count_for(1024 * 1024), 4);
        assert_eq!(range_count_for(1024 * 1024 * 1024), MAX_RANGES);
    }

    #[test]
    fn metadata_names_put_movies_at_root_and_sort_episodes_in_series_folders() {
        let temp = std::env::temp_dir().join(format!(
            "stremio-download-layout-test-{}-{}",
            std::process::id(),
            now_seconds()
        ));
        let root = temp.join(DOWNLOAD_SUBDIRECTORY);
        let movie_dir = root.join("movie-task-1");
        let episode_dir = root.join("episode-task-1");
        fs::create_dir_all(&movie_dir).unwrap();
        fs::create_dir_all(&episode_dir).unwrap();
        let movie = DownloadTask {
            id: "movie-task-1".into(),
            info_hash: "0123456789abcdef0123456789abcdef01234567".into(),
            file_idx: 0,
            sources: Vec::new(),
            title: "The Odyssey (2026)".into(),
            series_title: None,
            media_type: "movie".into(),
            poster: None,
            season: None,
            episode: None,
            stream_name: None,
            addon_name: None,
            description: None,
            status: DownloadStatus::Queued,
            total: 0,
            downloaded: 0,
            speed: 0,
            playback_position: 0.0,
            file_name: None,
            file_path: None,
            task_directory: movie_dir.to_string_lossy().into_owned(),
            range_count: 0,
            completed_ranges: Vec::new(),
            error: None,
            created_at: now_seconds(),
        };
        let (movie_name, movie_path) =
            allocate_output_path(&movie, "random.release-name.MKV", &[movie.clone()]).unwrap();
        assert_eq!(movie_name, "The Odyssey (2026).mkv");
        assert_eq!(movie_path.parent(), Some(root.as_path()));
        fs::write(&movie_path, b"keep this file").unwrap();
        let (collision_name, collision_path) =
            allocate_output_path(&movie, "random.release-name.MKV", &[movie.clone()]).unwrap();
        assert_eq!(collision_name, "The Odyssey (2026) [01234567-0].mkv");
        assert_ne!(collision_path, movie_path);
        assert_eq!(fs::read(&movie_path).unwrap(), b"keep this file");

        let mut episode = movie.clone();
        episode.id = "episode-task-1".into();
        episode.title = "A Beating Heart".into();
        episode.series_title = Some("Dexter: Resurrection".into());
        episode.media_type = "episode".into();
        episode.season = Some(1);
        episode.episode = Some(10);
        episode.task_directory = episode_dir.to_string_lossy().into_owned();
        let (episode_name, episode_path) =
            allocate_output_path(&episode, "unrelated-random-name.mkv", &[episode.clone()])
                .unwrap();
        assert_eq!(episode_name, "S01E10 - A Beating Heart.mkv");
        assert_eq!(
            episode_path.parent(),
            Some(
                root.join(SERIES_SUBDIRECTORY)
                    .join("Dexter Resurrection")
                    .join("Season 01")
                    .as_path()
            )
        );
        assert_eq!(
            safe_component("../Season\\One", "Series", 120),
            "Season One"
        );

        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn selecting_a_location_does_not_probe_or_create_download_directories() {
        let temp = std::env::temp_dir().join(format!(
            "stremio-download-location-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let selected = temp.join("picked");
        fs::create_dir_all(&selected).unwrap();
        let download_folder = selected.join(DOWNLOAD_SUBDIRECTORY);
        let manager = DownloadManager::new_with_server_base_url(
            temp.join("state/downloads.json"),
            Some(selected.clone()),
            Url::parse("http://127.0.0.1:0/").unwrap(),
        )
        .unwrap();

        let returned = manager.set_location(&selected).unwrap();

        assert_eq!(returned, selected.canonicalize().unwrap());
        assert_eq!(manager.location(), download_folder);
        assert!(!download_folder.exists());
        drop(manager);
        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn available_space_uses_an_existing_parent_before_first_download() {
        let temp = std::env::temp_dir().join(format!(
            "stremio-download-space-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&temp).unwrap();

        assert!(available_space(&temp.join("not-created").join(DOWNLOAD_SUBDIRECTORY)).is_some());

        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn simultaneous_download_limit_is_configurable_and_bounded() {
        let temp = std::env::temp_dir().join(format!(
            "stremio-download-concurrency-test-{}-{}",
            std::process::id(),
            now_seconds()
        ));
        let location = temp.join("location");
        fs::create_dir_all(&location).unwrap();
        let manager = DownloadManager::new_with_server_base_url(
            temp.join("state/downloads.json"),
            Some(location),
            Url::parse("http://127.0.0.1:0/").unwrap(),
        )
        .unwrap();

        assert_eq!(
            manager.max_concurrent_downloads(),
            DEFAULT_MAX_ACTIVE_DOWNLOADS
        );
        assert_eq!(manager.set_max_concurrent_downloads(1), 1);
        assert_eq!(manager.snapshot().max_concurrent_downloads, 1);
        assert_eq!(manager.set_max_concurrent_downloads(6), 6);
        assert_eq!(manager.set_max_concurrent_downloads(0), 1);
        assert_eq!(
            manager.set_max_concurrent_downloads(100),
            MAX_ACTIVE_DOWNLOADS
        );
        assert_eq!(
            manager.snapshot().max_concurrent_downloads,
            MAX_ACTIVE_DOWNLOADS
        );

        drop(manager);
        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn completed_file_and_metadata_are_restored_and_missing_or_symlinked_files_are_rejected() {
        let temp = std::env::temp_dir().join(format!(
            "stremio-download-metadata-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let location = temp.join("location");
        let download_root = location.join(DOWNLOAD_SUBDIRECTORY);
        let task_directory = download_root
            .join(TASK_DATA_SUBDIRECTORY)
            .join("task-metadata-1");
        let organized_file_path = download_root
            .join(SERIES_SUBDIRECTORY)
            .join("Example Series")
            .join("Season 02")
            .join("S02E04 - Pilot.mkv");
        fs::create_dir_all(&task_directory).unwrap();
        fs::create_dir_all(organized_file_path.parent().unwrap()).unwrap();
        fs::write(&organized_file_path, b"video").unwrap();
        let task = DownloadTask {
            id: "task-metadata-1".into(),
            info_hash: "0123456789abcdef0123456789abcdef01234567".into(),
            file_idx: 3,
            sources: vec!["dht:0123456789abcdef0123456789abcdef01234567".into()],
            title: "Pilot".into(),
            series_title: Some("Example Series".into()),
            media_type: "episode".into(),
            poster: Some("https://example.invalid/poster.jpg".into()),
            season: Some(2),
            episode: Some(4),
            stream_name: Some("Example Series S02E04 1080p".into()),
            addon_name: Some("Torrentio".into()),
            description: Some("1080p WEB-DL".into()),
            status: DownloadStatus::Completed,
            total: 5,
            downloaded: 5,
            speed: 0,
            playback_position: 0.0,
            file_name: Some("S02E04 - Pilot.mkv".into()),
            file_path: Some(organized_file_path.to_string_lossy().into_owned()),
            task_directory: task_directory.to_string_lossy().into_owned(),
            range_count: 1,
            completed_ranges: vec![true],
            error: None,
            created_at: now_seconds(),
        };
        let state_file = temp.join("state/downloads.json");
        let persisted = Persisted {
            version: 1,
            tasks: std::slice::from_ref(&task),
        };
        atomic_write(&state_file, &serde_json::to_vec(&persisted).unwrap()).unwrap();

        let manager = DownloadManager::new_with_server_base_url(
            state_file.clone(),
            Some(location.clone()),
            Url::parse("http://127.0.0.1:0/").unwrap(),
        )
        .unwrap();
        let item = manager.snapshot().tasks.pop().unwrap();
        assert_eq!(item.title, "Pilot");
        assert_eq!(item.series_title.as_deref(), Some("Example Series"));
        assert_eq!(
            item.poster.as_deref(),
            Some("https://example.invalid/poster.jpg")
        );
        assert_eq!(item.season, Some(2));
        assert_eq!(item.episode, Some(4));
        assert_eq!(
            item.stream_name.as_deref(),
            Some("Example Series S02E04 1080p")
        );
        assert_eq!(item.addon_name.as_deref(), Some("Torrentio"));
        assert_eq!(item.file_name.as_deref(), Some("S02E04 - Pilot.mkv"));
        assert_eq!(fs::read(&organized_file_path).unwrap(), b"video");
        assert_eq!(manager.snapshot().storage_used, 5);
        assert_eq!(item.status, DownloadStatus::Completed);
        assert_eq!(
            Url::parse(item.file_url.as_deref().unwrap())
                .unwrap()
                .to_file_path()
                .unwrap(),
            organized_file_path
        );
        drop(manager);

        fs::remove_file(&organized_file_path).unwrap();
        let missing_manager = DownloadManager::new_with_server_base_url(
            state_file.clone(),
            Some(location.clone()),
            Url::parse("http://127.0.0.1:0/").unwrap(),
        )
        .unwrap();
        let missing = missing_manager.snapshot().tasks.pop().unwrap();
        assert_eq!(missing.status, DownloadStatus::Failed);
        assert!(missing.file_url.is_none());
        drop(missing_manager);

        fs::write(&organized_file_path, b"video").unwrap();
        let persisted = Persisted {
            version: 1,
            tasks: std::slice::from_ref(&task),
        };
        atomic_write(&state_file, &serde_json::to_vec(&persisted).unwrap()).unwrap();
        let outside = temp.join("outside.mkv");
        fs::write(&outside, b"other").unwrap();
        fs::remove_file(&organized_file_path).unwrap();
        std::os::unix::fs::symlink(&outside, &organized_file_path).unwrap();
        let symlink_manager = DownloadManager::new_with_server_base_url(
            state_file,
            Some(location),
            Url::parse("http://127.0.0.1:0/").unwrap(),
        )
        .unwrap();
        let symlinked = symlink_manager.snapshot().tasks.pop().unwrap();
        assert_eq!(symlinked.status, DownloadStatus::Failed);
        assert!(symlinked.file_url.is_none());
        drop(symlink_manager);
        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn deleting_an_organized_download_preserves_other_series_files() {
        let temp = std::env::temp_dir().join(format!(
            "stremio-download-delete-test-{}-{}",
            std::process::id(),
            now_seconds()
        ));
        let root = temp.join(DOWNLOAD_SUBDIRECTORY);
        let task_directory = root.join("task-delete-1");
        let series_directory = root
            .join(SERIES_SUBDIRECTORY)
            .join("Example Series")
            .join("Season 01");
        fs::create_dir_all(&task_directory).unwrap();
        fs::create_dir_all(&series_directory).unwrap();
        let output_file = series_directory.join("S01E01 - Pilot.mkv");
        let unrelated = series_directory.join("notes.txt");
        fs::write(&output_file, b"download").unwrap();
        fs::write(&unrelated, b"keep").unwrap();

        remove_download_data(&task_directory, Some(&output_file));

        assert!(!task_directory.exists());
        assert!(!output_file.exists());
        assert_eq!(fs::read(unrelated).unwrap(), b"keep");
        assert!(series_directory.exists());
        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn content_range_must_match_requested_span_and_file_size() {
        let mut headers = header::HeaderMap::new();
        headers.insert(
            header::CONTENT_RANGE,
            header::HeaderValue::from_static("bytes 100-199/1000"),
        );
        assert!(validate_content_range(&headers, 100, 199, 1000).is_ok());
        assert!(validate_content_range(&headers, 100, 199, 999).is_err());
        assert!(validate_content_range(&headers, 101, 199, 1000).is_err());
    }

    #[test]
    fn task_paths_are_limited_to_their_dedicated_folder() {
        let temp = std::env::temp_dir().join(format!(
            "stremio-download-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let downloads = temp.join(DOWNLOAD_SUBDIRECTORY);
        let task = downloads.join("task-1");
        fs::create_dir_all(&task).unwrap();
        assert_eq!(safe_task_directory("task-1", &task), Some(task.clone()));
        assert!(safe_task_directory("../important", &temp.join("important")).is_none());

        let hidden_task = downloads.join(TASK_DATA_SUBDIRECTORY).join("task-2");
        fs::create_dir_all(&hidden_task).unwrap();
        assert_eq!(
            safe_task_directory("task-2", &hidden_task),
            Some(hidden_task.clone())
        );

        let outside = temp.join("outside");
        fs::create_dir_all(&outside).unwrap();
        let symlinked_task = downloads.join("task-link");
        std::os::unix::fs::symlink(&outside, &symlinked_task).unwrap();
        assert!(safe_task_directory("task-link", &symlinked_task).is_none());

        fs::remove_dir_all(temp).unwrap();
    }

    #[tokio::test]
    async fn ranged_downloads_run_in_parallel_and_resume_missing_ranges_after_restart() {
        let temp = std::env::temp_dir().join(format!(
            "stremio-download-flow-test-{}-{}",
            std::process::id(),
            now_seconds()
        ));
        let location = temp.join("location");
        fs::create_dir_all(&location).unwrap();

        let data = Arc::new(
            (0..(2 * 1024 * 1024))
                .map(|index| (index % 251) as u8)
                .collect::<Vec<_>>(),
        );
        let range_requests = Arc::new(Mutex::new(HashMap::<(String, u64), usize>::new()));
        let active_ranges = Arc::new(AtomicUsize::new(0));
        let max_active_ranges = Arc::new(AtomicUsize::new(0));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_url =
            Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn({
            let data = data.clone();
            let range_requests = range_requests.clone();
            let active_ranges = active_ranges.clone();
            let max_active_ranges = max_active_ranges.clone();
            async move {
                while let Ok((stream, _)) = listener.accept().await {
                    tokio::spawn(handle_mock_request(
                        stream,
                        data.clone(),
                        range_requests.clone(),
                        active_ranges.clone(),
                        max_active_ranges.clone(),
                    ));
                }
            }
        });

        let state_file = temp.join("downloads.json");
        let manager = DownloadManager::new_with_server_base_url(
            state_file.clone(),
            Some(location.clone()),
            server_url.clone(),
        )
        .unwrap();
        let task = manager
            .add(DownloadInput {
                info_hash: "0123456789abcdef0123456789abcdef01234567".into(),
                file_idx: 0,
                sources: Vec::new(),
                title: "Mock Movie".into(),
                series_title: None,
                media_type: "movie".into(),
                poster: None,
                season: None,
                episode: None,
                stream_name: None,
                addon_name: Some("Torrentio".into()),
                description: None,
            })
            .unwrap();
        assert_eq!(
            Path::new(&task.task_directory)
                .parent()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str()),
            Some(TASK_DATA_SUBDIRECTORY)
        );
        let downloaded = wait_for_status(&manager, &task.id, DownloadStatus::Completed).await;
        let first_file = Url::parse(downloaded.file_url.as_deref().unwrap())
            .unwrap()
            .to_file_path()
            .unwrap();
        assert_eq!(
            first_file,
            location.join(DOWNLOAD_SUBDIRECTORY).join("Mock Movie.mp4")
        );
        assert_eq!(fs::read(first_file).unwrap(), *data);
        assert!(max_active_ranges.load(Ordering::SeqCst) >= 2);

        let range_count = range_count_for(data.len() as u64);
        let completed_ranges = vec![true; range_count - 1]
            .into_iter()
            .chain(std::iter::once(false))
            .collect::<Vec<_>>();
        let resumed_task_id = format!("{}-1-{}", &task.info_hash[..8], now_seconds());
        let task_directory = location.join(DOWNLOAD_SUBDIRECTORY).join(&resumed_task_id);
        fs::create_dir_all(&task_directory).unwrap();
        let part_path = task_directory.join("download.part");
        let part_file = tokio::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&part_path)
            .await
            .unwrap();
        part_file.set_len(data.len() as u64).await.unwrap();
        drop(part_file);
        let mut part_file = tokio::fs::OpenOptions::new()
            .write(true)
            .open(&part_path)
            .await
            .unwrap();
        for index in 0..range_count - 1 {
            let start = data.len() * index / range_count;
            let end = data.len() * (index + 1) / range_count;
            part_file
                .seek(std::io::SeekFrom::Start(start as u64))
                .await
                .unwrap();
            part_file.write_all(&data[start..end]).await.unwrap();
        }
        part_file.sync_data().await.unwrap();

        let mut interrupted = task.clone();
        interrupted.id = resumed_task_id.clone();
        interrupted.file_idx = 1;
        interrupted.status = DownloadStatus::Queued;
        interrupted.total = data.len() as u64;
        interrupted.downloaded = (0..range_count - 1)
            .map(|index| {
                data.len() as u64 * (index + 1) as u64 / range_count as u64
                    - data.len() as u64 * index as u64 / range_count as u64
            })
            .sum();
        interrupted.speed = 0;
        interrupted.file_name = Some("mock-video.mp4".into());
        interrupted.file_path = None;
        interrupted.task_directory = task_directory.to_string_lossy().into_owned();
        interrupted.range_count = range_count;
        interrupted.completed_ranges = completed_ranges.clone();
        interrupted.error = None;
        {
            let mut state = manager.inner.state.lock().unwrap();
            state.tasks.push(interrupted);
            manager.persist_locked(&state);
        }

        drop(manager);
        let resumed = DownloadManager::new_with_server_base_url(
            state_file,
            Some(location.clone()),
            server_url,
        )
        .unwrap();
        resumed.recover();
        let completed =
            wait_for_status(&resumed, &resumed_task_id, DownloadStatus::Completed).await;
        let file_url = completed.file_url.as_deref().unwrap();
        assert!(file_url.starts_with("file://"));
        let file_path = Url::parse(file_url).unwrap().to_file_path().unwrap();
        assert_eq!(fs::read(&file_path).unwrap(), *data);

        let counts = range_requests.lock().unwrap();
        let first_path = format!("/{}/0", task.info_hash);
        let resumed_path = format!("/{}/1", task.info_hash);
        for index in 0..range_count {
            let start = data.len() as u64 * index as u64 / range_count as u64;
            let first_count = counts
                .get(&(first_path.clone(), start))
                .copied()
                .unwrap_or_default();
            assert_eq!(
                first_count, 1,
                "initial range starting at {start} was not requested once"
            );
            let resumed_count = counts
                .get(&(resumed_path.clone(), start))
                .copied()
                .unwrap_or_default();
            if index < range_count - 1 {
                assert_eq!(
                    resumed_count, 0,
                    "completed byte range starting at {start} was requested again"
                );
            } else {
                assert_eq!(
                    resumed_count, 1,
                    "missing byte range starting at {start} was not resumed"
                );
            }
        }
        drop(counts);

        resumed.delete(&resumed_task_id);
        for _ in 0..100 {
            if !file_path.exists() {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !file_path.exists(),
            "deleting a download must remove its file"
        );
        assert!(
            resumed
                .snapshot()
                .tasks
                .iter()
                .all(|item| item.id != resumed_task_id)
        );

        let redownload = resumed
            .add(DownloadInput {
                info_hash: task.info_hash.clone(),
                file_idx: 1,
                sources: Vec::new(),
                title: "Mock Movie".into(),
                series_title: None,
                media_type: "movie".into(),
                poster: None,
                season: None,
                episode: None,
                stream_name: None,
                addon_name: Some("Torrentio".into()),
                description: None,
            })
            .unwrap();
        let redownloaded =
            wait_for_status(&resumed, &redownload.id, DownloadStatus::Completed).await;
        let redownloaded_path = Url::parse(redownloaded.file_url.as_deref().unwrap())
            .unwrap()
            .to_file_path()
            .unwrap();
        assert_eq!(fs::read(&redownloaded_path).unwrap(), *data);
        let counts = range_requests.lock().unwrap();
        for index in 0..range_count {
            let start = data.len() as u64 * index as u64 / range_count as u64;
            let expected_count = if index + 1 == range_count { 2 } else { 1 };
            assert_eq!(
                counts
                    .get(&(resumed_path.clone(), start))
                    .copied()
                    .unwrap_or_default(),
                expected_count,
                "redownloading after delete must request each range again"
            );
        }

        drop(resumed);
        server.abort();
        fs::remove_dir_all(temp).unwrap();
    }
}
