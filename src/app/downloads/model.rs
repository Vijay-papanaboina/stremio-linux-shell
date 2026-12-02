use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DownloadInput {
    pub info_hash: String,
    pub file_idx: i32,
    #[serde(default)]
    pub sources: Vec<String>,
    pub title: String,
    #[serde(default)]
    pub series_title: Option<String>,
    #[serde(default)]
    pub media_type: String,
    #[serde(default)]
    pub poster: Option<String>,
    #[serde(default)]
    pub season: Option<i32>,
    #[serde(default)]
    pub episode: Option<i32>,
    #[serde(default)]
    pub stream_name: Option<String>,
    #[serde(default)]
    pub addon_name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadTask {
    pub id: String,
    pub info_hash: String,
    pub file_idx: u32,
    pub sources: Vec<String>,
    pub title: String,
    #[serde(default)]
    pub series_title: Option<String>,
    pub media_type: String,
    pub poster: Option<String>,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    pub stream_name: Option<String>,
    pub addon_name: Option<String>,
    pub description: Option<String>,
    pub status: DownloadStatus,
    pub total: u64,
    pub downloaded: u64,
    pub speed: u64,
    #[serde(default)]
    pub playback_position: f64,
    pub file_name: Option<String>,
    pub file_path: Option<String>,
    pub task_directory: String,
    pub range_count: usize,
    pub completed_ranges: Vec<bool>,
    pub error: Option<String>,
    pub created_at: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DownloadItem {
    pub id: String,
    pub title: String,
    pub series_title: Option<String>,
    pub media_type: String,
    pub poster: Option<String>,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    pub stream_name: Option<String>,
    pub addon_name: Option<String>,
    pub description: Option<String>,
    pub status: DownloadStatus,
    pub total: u64,
    pub downloaded: u64,
    pub speed: u64,
    pub playback_position: f64,
    pub file_name: Option<String>,
    pub file_url: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DownloadStatus {
    Queued,
    Downloading,
    Paused,
    Completed,
    Failed,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DownloadSnapshot {
    pub tasks: Vec<DownloadItem>,
    pub location: String,
    pub storage_used: u64,
    pub available_bytes: Option<u64>,
    pub max_concurrent_downloads: usize,
}
