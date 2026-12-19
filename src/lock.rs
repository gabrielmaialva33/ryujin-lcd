//! Allows one `ryujin run` per session. Single commands are serialized by `Usb::lock`.

use std::fs::{File, TryLockError};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};

fn open(name: &str) -> Result<File> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .context("XDG_RUNTIME_DIR is not set")?;
    let path = dir.join(name);
    File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))
}

pub fn daemon() -> Result<File> {
    let file = open("ryujin-daemon.lock")?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => bail!("`ryujin run` is already active"),
        Err(TryLockError::Error(e)) => Err(e).context("cannot lock the daemon file"),
    }
}

pub fn daemon_is_active() -> bool {
    open("ryujin-daemon.lock").is_ok_and(|f| matches!(f.try_lock(), Err(TryLockError::WouldBlock)))
}
