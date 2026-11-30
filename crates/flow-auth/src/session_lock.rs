use chrono::Utc;
use flow_core::{FlowError, FlowResult};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockHolder {
    pub pid: u32,
    pub started_at: String,
    pub mode: String,
}

/// Exclusive OS-level advisory lock ensuring only one process owns/rotates Google session cookies.
pub struct SessionLock {
    file: File,
    path: PathBuf,
}

impl SessionLock {
    pub fn acquire(state_dir: &Path, mode: &str) -> FlowResult<Self> {
        fs::create_dir_all(state_dir)?;
        let path = state_dir.join("session.lock");
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)?;

        if file.try_lock_exclusive().is_err() {
            let mut raw = String::new();
            let _ = file.seek(SeekFrom::Start(0));
            let _ = file.read_to_string(&mut raw);
            let pid = serde_json::from_str::<LockHolder>(&raw)
                .map(|h| h.pid.to_string())
                .unwrap_or_else(|_| "unknown".into());
            return Err(FlowError::SessionLocked { pid });
        }

        let holder = LockHolder {
            pid: std::process::id(),
            started_at: Utc::now().to_rfc3339(),
            mode: mode.to_string(),
        };
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(serde_json::to_string_pretty(&holder).unwrap_or_default().as_bytes())?;
        file.flush()?;

        Ok(Self { file, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}
