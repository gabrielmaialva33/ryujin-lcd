//! Keeps a copy of every file this program stored, so a window can show what each slot holds.
//!
//! The cooler cannot send a stored file back and its storage table has no sizes, so a slot is
//! only known by what was sent to it. A copy is written once the upload is verified and removed
//! as soon as the slot starts to change or is found empty. Copies are a convenience: failing to
//! write one never fails the upload.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::pending;
use crate::protocol::Media;

/// Without a directory the copies are not kept at all.
#[derive(Debug, Default)]
pub struct Copies {
    dir: Option<PathBuf>,
}

impl Copies {
    pub fn on_disk() -> Result<Self> {
        Ok(Self::at(pending::state_dir()?.join("copies")))
    }

    pub fn at(dir: PathBuf) -> Self {
        Self { dir: Some(dir) }
    }

    /// Where the copy of a slot is, whether or not there is one.
    pub fn path(&self, media: Media, slot: u8) -> Option<PathBuf> {
        let extension = match media {
            Media::Gif => "gif",
            Media::Jpg => "jpg",
        };
        Some(
            self.dir
                .as_ref()?
                .join(format!("{}-{slot}.{extension}", media.name())),
        )
    }

    /// Replaces the copy atomically: a reader sees the old file or the new one, never half.
    pub fn keep(&self, media: Media, slot: u8, data: &[u8]) -> Result<()> {
        let Some(path) = self.path(media, slot) else {
            return Ok(());
        };
        write(&path, data).with_context(|| format!("cannot write {}", path.display()))
    }

    pub fn forget(&self, media: Media, slot: u8) -> Result<()> {
        let Some(path) = self.path(media, slot) else {
            return Ok(());
        };
        match fs::remove_file(&path) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                Err(e).with_context(|| format!("cannot remove {}", path.display()))
            }
            _ => Ok(()),
        }
    }
}

fn write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("/"));
    fs::create_dir_all(dir)?;
    let new = path.with_extension("new");
    fs::write(&new, data)?;
    fs::rename(&new, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_is_replaced_and_forgotten() {
        let dir = std::env::temp_dir().join(format!("ryujin-copies-{}", std::process::id()));
        let copies = Copies::at(dir.clone());
        let path = copies.path(Media::Gif, 3).unwrap();
        assert!(path.ends_with("gif-3.gif"));
        copies.keep(Media::Gif, 3, b"one").unwrap();
        copies.keep(Media::Gif, 3, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        copies.forget(Media::Gif, 3).unwrap();
        copies.forget(Media::Gif, 3).unwrap();
        assert!(!path.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn without_a_directory_nothing_is_kept() {
        let copies = Copies::default();
        assert!(copies.path(Media::Jpg, 0).is_none());
        copies.keep(Media::Jpg, 0, b"x").unwrap();
        copies.forget(Media::Jpg, 0).unwrap();
    }
}
