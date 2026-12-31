use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{Settings, Subtitle};

pub fn data_dir() -> Result<PathBuf> {
    // Keeps experiments away from the real settings, models and backups.
    if let Some(folder) = std::env::var_os("TINYSUB_DATA") {
        return Ok(folder.into());
    }
    let data = dirs::data_local_dir().context("This user has no folder for application data.")?;
    Ok(data.join("tinysub"))
}

/// Also fills in settings that are missing from the file of an older version.
pub fn default_settings() -> Settings {
    Settings {
        language: 0,
        threads: 0,
        words: "".into(),
        line_width: 42,
        caption_size: 2,
        theme: 0,
        gpu_video: true,
        backup: true,
        confirm_close: true,
        volume: 100.0,
        speech_text: "".into(),
        voice: "".into(),
        speaker: 1,
        speech_speed: 1.0,
        speech_pause: 0.3,
    }
}

pub fn load_settings() -> Settings {
    data_dir().ok().and_then(|dir| read(&dir.join("settings.json"))).unwrap_or_else(default_settings)
}

pub fn save_settings(settings: &Settings) -> Result<()> {
    let mut settings = settings.clone();
    if !settings.backup {
        settings.speech_text = "".into();
    }
    write(&data_dir()?.join("settings.json"), &settings)
}

#[derive(Serialize, Deserialize)]
pub struct Backup {
    pub media: PathBuf,
    pub position: i32,
    pub subtitles: Vec<Subtitle>,
}

/// The backup of one window. It stays locked while the window is open, so a second window uses another file.
pub struct BackupFile {
    path: PathBuf,
    _lock: File,
}

impl BackupFile {
    pub fn claim() -> Result<Self> {
        let dir = data_dir()?;
        fs::create_dir_all(&dir)?;
        let mut number = 1;
        loop {
            let lock = File::create(dir.join(format!("backup-{number}.lock")))?;
            match lock.try_lock() {
                Ok(()) => return Ok(Self { path: dir.join(format!("backup-{number}.json")), _lock: lock }),
                Err(TryLockError::WouldBlock) => number += 1,
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
    }

    /// A folder for temporary files, relative to the data folder. Files of an earlier run are removed.
    pub fn speech_folder(&self) -> Result<String> {
        let folder = self.path.file_stem().unwrap().to_string_lossy().replace("backup", "speech");
        let path = data_dir()?.join(&folder);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path)?;
        Ok(folder)
    }

    pub fn load(&self) -> Option<Backup> {
        read(&self.path)
    }

    pub fn save(&self, backup: &Backup) -> Result<()> {
        write(&self.path, backup)
    }

    pub fn remove(&self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn read<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// Renamed at the end, so that an interrupted write never damages the previous file.
fn write(path: &Path, value: &impl Serialize) -> Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    let partial = path.with_extension("part");
    fs::write(&partial, serde_json::to_vec_pretty(value)?)?;
    Ok(fs::rename(partial, path)?)
}
