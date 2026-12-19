//! Remembers which slots an upload was writing, so that nothing plays a partial file by itself.
//!
//! The cooler marks a slot as used when a write starts, and its contents cannot be read back. The
//! list is on disk because a crash or a power loss is the case that leaves a partial file.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::protocol::Media;

/// Without a path the list stays in memory. Access is serialized by the lock on the cooler.
#[derive(Debug, Default)]
pub struct Pending {
    path: Option<PathBuf>,
    memory: BTreeSet<String>,
}

fn key(media: Media, slot: u8) -> String {
    format!("{} {slot}", media.name())
}

impl Pending {
    pub fn on_disk() -> Result<Self> {
        Ok(Self::at(state_dir()?.join("pending")))
    }

    fn at(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            memory: BTreeSet::new(),
        }
    }

    /// Reads the file every time: another process may have changed it.
    fn load(&self) -> Result<BTreeSet<String>> {
        let Some(path) = &self.path else {
            return Ok(self.memory.clone());
        };
        match fs::read_to_string(path) {
            Ok(text) => Ok(text.lines().map(str::to_owned).collect()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(BTreeSet::new()),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    fn save(&mut self, slots: BTreeSet<String>) -> Result<()> {
        if let Some(path) = &self.path {
            write(path, &slots).with_context(|| format!("cannot write {}", path.display()))?;
        } else {
            self.memory = slots;
        }
        Ok(())
    }

    pub fn contains(&self, media: Media, slot: u8) -> Result<bool> {
        Ok(self.load()?.contains(&key(media, slot)))
    }

    pub fn add(&mut self, media: Media, slot: u8) -> Result<()> {
        let mut slots = self.load()?;
        if slots.insert(key(media, slot)) {
            self.save(slots)?;
        }
        Ok(())
    }

    pub fn remove(&mut self, media: Media, slot: u8) -> Result<()> {
        let mut slots = self.load()?;
        if slots.remove(&key(media, slot)) {
            self.save(slots)?;
        }
        Ok(())
    }
}

/// `$XDG_STATE_HOME/ryujin`, by default `~/.local/state/ryujin`.
pub fn state_dir() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    let base = match base {
        Some(dir) => dir,
        None => std::env::home_dir()
            .context("no home directory")?
            .join(".local/state"),
    };
    Ok(base.join("ryujin"))
}

/// Survives a power loss: the new file is on disk before it takes the place of the old one.
fn write(path: &Path, slots: &BTreeSet<String>) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("/"));
    fs::create_dir_all(dir)?;
    let new = path.with_extension("new");
    let mut file = File::create(&new)?;
    for slot in slots {
        writeln!(file, "{slot}")?;
    }
    file.sync_all()?;
    fs::rename(&new, path)?;
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_process_sees_what_was_written() {
        let dir = std::env::temp_dir().join(format!("ryujin-pending-{}", std::process::id()));
        let path = dir.join("state/pending");
        let (mut upload, daemon) = (Pending::at(path.clone()), Pending::at(path));
        assert!(!daemon.contains(Media::Gif, 4).unwrap());
        upload.add(Media::Gif, 4).unwrap();
        upload.add(Media::Jpg, 1).unwrap();
        assert!(daemon.contains(Media::Gif, 4).unwrap());
        assert!(!daemon.contains(Media::Jpg, 4).unwrap());
        upload.remove(Media::Gif, 4).unwrap();
        assert!(!daemon.contains(Media::Gif, 4).unwrap());
        assert!(daemon.contains(Media::Jpg, 1).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }
}
