use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use ryujin_lcd::cooler::{Cooler, Upload};
use ryujin_lcd::media;
use ryujin_lcd::pending::Pending;
use ryujin_lcd::protocol::{Coolant, Media, SLOTS, Screen, Storage};
use ryujin_lcd::transport::Usb;

pub struct Status {
    pub model: &'static str,
    pub firmware: String,
    pub coolant: Coolant,
    pub screen: Screen,
    pub brightness: u8,
    pub storage: Storage,
    pub pending: Vec<(Media, u8)>,
}

impl Status {
    fn read(cooler: &mut Cooler<Usb>) -> Result<Self> {
        let list = Pending::on_disk()?;
        let mut pending = Vec::new();
        for media in [Media::Gif, Media::Jpg] {
            for slot in 0..SLOTS {
                if list.contains(media, slot)? {
                    pending.push((media, slot));
                }
            }
        }
        Ok(Self {
            model: cooler.io().model(),
            firmware: cooler.firmware()?,
            coolant: cooler.coolant()?,
            screen: cooler.screen()?,
            brightness: cooler.brightness()?,
            storage: cooler.storage()?,
            pending,
        })
    }
}

#[derive(Clone)]
pub struct Prepared {
    pub path: PathBuf,
    pub media: Media,
    pub data: Arc<Vec<u8>>,
    /// The converted file's first frame, RGBA at the panel's size, to show before storing it.
    pub preview: Option<Arc<Vec<u8>>>,
}

pub enum Action {
    Refresh,
    Prepare(PathBuf),
    Rog,
    Clock(bool),
    Brightness(u8),
    Show(Media, u8, bool),
    Delete(Media, u8),
    Store {
        file: Prepared,
        slot: u8,
        replace: bool,
        show: bool,
    },
}

pub enum Outcome {
    Status(Status),
    /// A refresh found the cooler in use, by `ryujin run` or a command: the last status still holds.
    Busy,
    Prepared(Prepared),
    Done(Action),
}

/// `ryujin run` holds the lock for a moment every round, and a command for as long as it runs.
const WAIT_FOR_LOCK: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct Progress {
    pub cancel: AtomicBool,
    pub percent: AtomicUsize,
}

impl Progress {
    fn update(&self, sent: usize, size: usize, quit: &AtomicBool) -> bool {
        self.percent.store(sent * 100 / size, Ordering::Relaxed);
        !self.cancel.load(Ordering::Relaxed) && !quit.load(Ordering::Relaxed)
    }
}

/// Takes the device lock, waiting up to `wait` unless cancelled or quitting.
fn take_lock(
    cooler: &Cooler<Usb>,
    wait: Duration,
    progress: &Progress,
    quit: &AtomicBool,
) -> Result<bool> {
    let deadline = Instant::now() + wait;
    loop {
        if cooler.io().try_lock()? {
            return Ok(true);
        }
        let stop = progress.cancel.load(Ordering::Relaxed) || quit.load(Ordering::Relaxed);
        if stop || Instant::now() >= deadline {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

impl Action {
    fn execute(self, progress: &Progress, quit: &AtomicBool) -> Result<Outcome> {
        if let Self::Prepare(path) = self {
            let (media, data) = media::prepare(&path)?;
            let preview = image::load_from_memory(&data)
                .ok()
                .map(|picture| Arc::new(picture.into_rgba8().into_raw()));
            return Ok(Outcome::Prepared(Prepared {
                path,
                media,
                data: Arc::new(data),
                preview,
            }));
        }

        // Dropping the handle releases the lock, including on every error path.
        let mut cooler = Cooler::open()?;
        // A refresh is only a look and comes back later; what the user asked for waits its turn.
        let refresh = matches!(self, Self::Refresh);
        let wait = if refresh {
            Duration::ZERO
        } else {
            WAIT_FOR_LOCK
        };
        if !take_lock(&cooler, wait, progress, quit)? {
            if refresh {
                return Ok(Outcome::Busy);
            }
            bail!("another program is using the cooler; try again shortly");
        }
        match self {
            Self::Refresh => return Ok(Outcome::Status(Status::read(&mut cooler)?)),
            Self::Prepare(_) => unreachable!(),
            Self::Rog => cooler.show_rog()?,
            Self::Clock(h24) => cooler.show_clock(h24)?,
            Self::Brightness(value) => cooler.set_brightness(value)?,
            Self::Show(media, slot, true) => cooler.show_anyway(media, slot)?,
            Self::Show(media, slot, false) => cooler.show(media, slot)?,
            Self::Delete(media, slot) => cooler.delete(media, slot)?,
            Self::Store {
                ref file,
                slot,
                replace,
                show,
            } => {
                let upload = Upload {
                    media: file.media,
                    data: &file.data,
                    slot,
                    replace,
                    show,
                };
                cooler.upload(&upload, |sent| {
                    progress.update(sent, upload.stored_size(), quit)
                })?;
            }
        }
        Ok(Outcome::Done(self))
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Refresh,
    Prepare,
    Upload,
    Command,
}

pub struct Job {
    pub kind: Kind,
    pub progress: Arc<Progress>,
    handle: Option<JoinHandle<Result<Outcome>>>,
}

impl Job {
    pub fn start(action: Action, quit: Arc<AtomicBool>) -> Result<Self> {
        let kind = match action {
            Action::Refresh => Kind::Refresh,
            Action::Prepare(_) => Kind::Prepare,
            Action::Store { .. } => Kind::Upload,
            _ => Kind::Command,
        };
        let progress = Arc::new(Progress::default());
        let shared = progress.clone();
        let handle = thread::Builder::new().spawn(move || action.execute(&shared, &quit))?;
        Ok(Self {
            kind,
            progress,
            handle: Some(handle),
        })
    }

    pub fn poll(&mut self) -> Option<Result<Outcome>> {
        if !self.handle.as_ref()?.is_finished() {
            return None;
        }
        Some(
            self.handle
                .take()?
                .join()
                .unwrap_or_else(|_| Err(anyhow!("Worker stopped unexpectedly"))),
        )
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // Even if the window backend exits without a close request, wait for staged cleanup.
        if let Some(handle) = self.handle.take() {
            self.progress.cancel.store(true, Ordering::Relaxed);
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_cancels_and_waits_for_cleanup() {
        let progress = Arc::new(Progress::default());
        let shared = progress.clone();
        let cleaned = Arc::new(AtomicBool::new(false));
        let done = cleaned.clone();
        let handle = thread::spawn(move || {
            let quit = AtomicBool::new(false);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while shared.update(4096, 8192, &quit) {
                assert!(std::time::Instant::now() < deadline);
                thread::yield_now();
            }
            done.store(true, Ordering::Relaxed);
            Ok(Outcome::Busy)
        });
        drop(Job {
            kind: Kind::Upload,
            progress,
            handle: Some(handle),
        });
        assert!(cleaned.load(Ordering::Relaxed));
    }
}
