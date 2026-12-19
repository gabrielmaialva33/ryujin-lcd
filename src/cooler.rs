//! Commands of the cooler, built on a [`Transport`].
//!
//! Nothing here writes pump or fan duty: the first duty command takes the pump off the
//! motherboard header and runs it at maximum (liquidctl issue 923). There is no raw command
//! either, because unknown ids may reach the firmware's format or chip-write functions.

use std::collections::VecDeque;
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};

use crate::copies::Copies;
use crate::pending::Pending;
use crate::protocol::{
    self as proto, Coolant, EVENT, Line, MAX_LINES, Media, SLOTS, Screen, Storage,
};
use crate::transport::{Transport, Usb};

const REPLY_TIMEOUT: Duration = Duration::from_secs(3);
const EVENT_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(20)
} else {
    Duration::from_secs(5)
};
const RETRY_PAUSE: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_secs(1)
};
/// The storage refresh answers in 30 ms, when it does.
const REFRESH_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(5)
} else {
    Duration::from_millis(500)
};
const REFRESH_ATTEMPTS: usize = 6;
const MAX_CHUNK: usize = 4096;

/// How far an upload got, which decides what may be cleaned up after a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Untouched,
    /// The start was requested but not confirmed: an older file may still be there.
    Opening,
    /// A start was never confirmed, but its end was: nothing is open.
    Closed,
    Writing,
    /// Every byte was acknowledged; only the end is unconfirmed.
    Sent,
}

/// A file to store. `replace` allows a used slot; `show` puts the file on screen afterwards.
#[derive(Debug, Clone, Copy)]
pub struct Upload<'a> {
    pub media: Media,
    pub slot: u8,
    pub data: &'a [u8],
    pub replace: bool,
    pub show: bool,
}

impl Upload<'_> {
    /// The cooler acknowledges a block as soon as the announced size is complete, and loses that
    /// event when the last block is short (measured on firmware 0108). GIF and JPEG decoders ignore
    /// what follows the end of the picture, so the padding is announced as part of the file.
    pub fn stored_size(&self) -> usize {
        self.data.len().next_multiple_of(MAX_CHUNK)
    }

    pub fn stored_kb(&self) -> usize {
        self.stored_size().div_ceil(1024)
    }
}

pub struct Cooler<T> {
    io: T,
    pending: Pending,
    copies: Copies,
    events: VecDeque<Vec<u8>>,
}

impl Cooler<Usb> {
    pub fn open() -> Result<Self> {
        Ok(Self {
            pending: Pending::on_disk()?,
            copies: Copies::on_disk()?,
            ..Self::new(Usb::open()?)
        })
    }
}

impl<T: Transport> Cooler<T> {
    pub fn new(io: T) -> Self {
        Self {
            io,
            pending: Pending::default(),
            copies: Copies::default(),
            events: VecDeque::new(),
        }
    }

    pub fn io(&self) -> &T {
        &self.io
    }

    /// The files this program stored, as far as it knows.
    pub fn copies(&self) -> &Copies {
        &self.copies
    }

    // --- requests and events ---------------------------------------------------

    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>> {
        let Some(report) = self.io.recv(timeout)? else {
            return Ok(None);
        };
        if report.first() == Some(&EVENT) {
            self.events.push_back(report[1..].to_vec());
        }
        Ok(Some(report))
    }

    fn send(&mut self, payload: &[u8]) -> Result<()> {
        let report = proto::report(payload)?;
        self.discard_old()?;
        self.io.send(&report)
    }

    /// Every open hidraw handle receives every reply, so answers to other programs may be queued.
    /// Events from before a command or a block are equally stale.
    fn discard_old(&mut self) -> Result<()> {
        while self.recv(Duration::ZERO)?.is_some() {}
        self.events.clear();
        Ok(())
    }

    fn request(&mut self, payload: &[u8]) -> Result<Vec<u8>> {
        self.send(payload)?;
        let want = proto::reply_id(payload[0]);
        let deadline = Instant::now() + REPLY_TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if let Some(reply) = self.recv(left)?
                && reply.starts_with(&[proto::COMMAND, want])
            {
                return Ok(reply);
            }
            ensure!(
                Instant::now() < deadline,
                "the cooler did not answer command {:02X}",
                payload[0]
            );
        }
    }

    /// Waits for an event whose bytes after the report id satisfy `matches`.
    fn wait_event(&mut self, matches: impl Fn(&[u8]) -> bool) -> Result<bool> {
        self.wait_event_for(EVENT_TIMEOUT, matches)
    }

    fn wait_event_for(
        &mut self,
        timeout: Duration,
        matches: impl Fn(&[u8]) -> bool,
    ) -> Result<bool> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(i) = self.events.iter().position(|e| matches(e)) {
                self.events.remove(i);
                return Ok(true);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            self.recv(left)?;
        }
    }

    // --- state -----------------------------------------------------------------

    pub fn firmware(&mut self) -> Result<String> {
        let reply = self.request(&[0x82])?;
        let text = reply.get(3..).context("short firmware reply")?;
        Ok(String::from_utf8_lossy(text)
            .trim_end_matches('\0')
            .to_owned())
    }

    pub fn coolant(&mut self) -> Result<Coolant> {
        Coolant::parse(&self.request(&[0x99])?)
    }

    pub fn screen(&mut self) -> Result<Screen> {
        Screen::parse(&self.request(&[0xD0])?)
    }

    /// While a GIF plays, the cooler loses the reply to a refresh, its event, or both (a third of
    /// the time on firmware 0108). The event alone proves the table is fresh, so wait for that one.
    pub fn storage(&mut self) -> Result<Storage> {
        for _ in 0..REFRESH_ATTEMPTS {
            self.send(&[0x71, 0x01, 0x01])?;
            if self.wait_event_for(REFRESH_TIMEOUT, |e| e.starts_with(&[0x12]))?
                // A late reply to the refresh has the same id as the table, but no contents.
                && let Ok(storage) = Storage::parse(&self.request(&[0xF1])?)
            {
                return Ok(storage);
            }
        }
        bail!("the cooler did not refresh its storage table")
    }

    pub fn brightness(&mut self) -> Result<u8> {
        self.request(&[0xDC])?
            .get(7)
            .copied()
            .context("short display reply")
    }

    pub fn set_brightness(&mut self, percent: u8) -> Result<()> {
        ensure!(percent <= 100, "brightness goes from 0 to 100");
        let mut status = self.request(&[0xDC])?;
        ensure!(status.len() >= 16, "short display reply");
        status[2] = 0x01;
        status[7] = percent; // the byte the backlight follows
        status[12] = percent; // the byte Armoury Crate writes
        self.request(&status[1..])?;
        let now = self.brightness()?;
        ensure!(now == percent, "the cooler kept brightness at {now}%");
        Ok(())
    }

    // --- screens ---------------------------------------------------------------

    /// A command is acknowledged before the panel switches, so read back what it shows.
    fn settle(&mut self, want: Screen) -> Result<()> {
        let deadline = Instant::now() + REPLY_TIMEOUT;
        loop {
            let now = self.screen()?;
            if now == want {
                return Ok(());
            }
            ensure!(
                Instant::now() < deadline,
                "asked for {want:?} but the panel still shows {now:?}"
            );
            sleep(Duration::from_millis(50));
        }
    }

    pub fn show_rog(&mut self) -> Result<()> {
        self.request(&[0x51, 0x14, 0x00, 0x00])?;
        self.settle(Screen::Rog)
    }

    /// Selecting an empty slot can reset the panel, so the slot is checked first.
    fn ensure_stored(&mut self, media: Media, slot: u8) -> Result<()> {
        let storage = self.storage()?;
        if slot < SLOTS && !storage.is_used(media, slot) {
            self.pending.remove(media, slot)?;
            let _gone = self.copies.forget(media, slot);
        }
        ensure!(
            storage.is_used(media, slot),
            "{} slot {slot} is empty (stored: {:?})",
            media.name(),
            storage.used(media)
        );
        Ok(())
    }

    /// Stored, and not left over from an upload that failed.
    pub fn is_playable(&mut self, media: Media, slot: u8) -> Result<bool> {
        Ok(self.storage()?.is_used(media, slot) && !self.pending.contains(media, slot)?)
    }

    pub fn show(&mut self, media: Media, slot: u8) -> Result<()> {
        ensure!(
            !self.pending.contains(media, slot)?,
            "the last upload to {0} slot {slot} did not finish, so the file may be damaged: upload it \
             again, delete it, or check it with `ryujin show {0} {slot} --force`",
            media.name()
        );
        self.play(media, slot)
    }

    /// Shows a file even if its upload did not finish, and trusts it from then on.
    pub fn show_anyway(&mut self, media: Media, slot: u8) -> Result<()> {
        self.play(media, slot)?;
        self.pending.remove(media, slot)
    }

    fn play(&mut self, media: Media, slot: u8) -> Result<()> {
        self.ensure_stored(media, slot)?;
        match media {
            Media::Gif => {
                self.request(&proto::play_list(0x10, 0x01, slot))?;
                self.request(&[0x51, 0x10, 0x01, slot])?;
                self.settle(Screen::Gif(slot))
            }
            Media::Jpg => {
                self.request(&[0x60, 0x00, 0x01, 0x10, slot])?;
                for line in 0..6 {
                    self.request(&proto::empty_banner_line(line))?;
                }
                self.request(&proto::play_list(0x04, 0x00, slot))?;
                self.request(&[0x51, 0x1F])?;
                self.settle(Screen::Picture)
            }
        }
    }

    pub fn show_clock(&mut self, h24: bool) -> Result<()> {
        self.request(&proto::clock(&jiff::Zoned::now().datetime(), h24))?;
        self.request(&proto::play_list(0x08, 0x00, 0x01))?;
        self.request(&[0x51, 0x08, 0x00, 0x01])?;
        self.settle(Screen::Clock)
    }

    pub fn show_sensors(&mut self, lines: &[Line]) -> Result<()> {
        ensure!(
            (1..=MAX_LINES).contains(&lines.len()),
            "the sensor page has 1 to {MAX_LINES} lines"
        );
        self.request(&proto::page_begin())?;
        for (i, line) in lines.iter().enumerate() {
            self.request(&proto::page_line(i, line))?;
        }
        self.request(&proto::page_commit(lines.len()))?;
        self.request(&[0x51, 0x21])?;
        self.settle(Screen::Sensors)
    }

    /// Replaces one line in place. Redrawing the whole page would flicker.
    pub fn update_sensor(&mut self, index: usize, line: &Line) -> Result<()> {
        ensure!(index < MAX_LINES, "the sensor page has {MAX_LINES} lines");
        self.request(&proto::page_line(index, line)).map(drop)
    }

    // --- storage ---------------------------------------------------------------

    /// `progress` gets the bytes sent so far and returns false to cancel. On failure the error says
    /// what is left in the slot. Either way the screen is not left on the waiting page.
    pub fn upload(&mut self, file: &Upload, mut progress: impl FnMut(usize) -> bool) -> Result<()> {
        let Upload { media, slot, .. } = *file;
        let name = media.name();
        ensure!(slot < SLOTS, "slots go from 0 to {}", SLOTS - 1);
        ensure!(!file.data.is_empty(), "the file is empty");
        self.io.claim_bulk()?;
        ensure!(progress(0), "cancelled");
        let storage = self.storage()?;
        let was_used = storage.is_used(media, slot);
        ensure!(
            file.replace || !was_used,
            "{name} slot {slot} is in use; pick another or add --force to replace it"
        );
        // What a replaced file gives back is unknown, so it does not count.
        ensure!(
            file.stored_kb() <= storage.free_kb as usize,
            "the converted file takes {} KB and the cooler has {} KB free",
            file.stored_kb(),
            storage.free_kb
        );
        let back = match self.screen()? {
            // A picture cannot be replaced while it is shown, and the cooler does not say which
            // one it is showing, so it cannot be brought back either.
            Screen::Picture if was_used && media == Media::Jpg => Some(Screen::Rog),
            before => animation(before),
        };
        let stored = self
            .pause(back)
            .and_then(|()| self.store(file, was_used, &mut progress));
        if let Err(error) = stored {
            return Err(match self.resume(back) {
                Ok(()) => error,
                Err(e) => anyhow!("{error:#}; the screen could not be restored: {e:#}"),
            });
        }
        if file.show {
            self.show(media, slot)
                .or_else(|e| self.resume(back).and(Err(e)))
                .with_context(|| format!("stored in {name} slot {slot}, but not shown"))
        } else {
            self.resume(back).with_context(|| {
                format!("stored in {name} slot {slot}, but the screen could not be restored")
            })
        }
    }

    fn store(
        &mut self,
        file: &Upload,
        was_used: bool,
        progress: &mut impl FnMut(usize) -> bool,
    ) -> Result<()> {
        let Upload { media, slot, .. } = *file;
        let name = media.name();
        let mut stage = Stage::Untouched;
        if let Err(error) = self.write_file(file, progress, &mut stage) {
            return Err(error.context(self.clean_up(media, slot, stage, was_used)));
        }
        let stored = self
            .storage()
            .with_context(|| format!("sent, but {name} slot {slot} could not be checked"))?
            .is_used(media, slot);
        self.pending.remove(media, slot)?;
        ensure!(
            stored,
            "the cooler accepted the file but {name} slot {slot} is empty"
        );
        // Only a convenience for showing what the slot holds; the file itself is stored.
        let _kept = self.copies.keep(media, slot, file.data);
        Ok(())
    }

    fn write_file(
        &mut self,
        file: &Upload,
        progress: &mut impl FnMut(usize) -> bool,
        stage: &mut Stage,
    ) -> Result<()> {
        let mut data = file.data.to_vec();
        data.resize(file.stored_size(), 0);
        let size = u32::try_from(data.len()).context("the file is too large")?;
        self.begin_write(file.media, file.slot, progress, stage)?;
        let mut announce = vec![0x7F, 0x02];
        announce.extend(size.to_le_bytes());
        let reply = self.request(&announce)?;
        let chunk = match reply.get(3..5) {
            Some(b) => usize::from(u16::from_le_bytes([b[0], b[1]])),
            None => bail!("short transfer reply"),
        };
        ensure!(
            (1..=MAX_CHUNK).contains(&chunk),
            "the cooler asked for {chunk}-byte chunks"
        );
        let mut sent = 0;
        for part in data.chunks(chunk) {
            ensure!(progress(sent), "cancelled");
            let mut block = part.to_vec();
            block.resize(chunk, 0);
            self.discard_old()?;
            self.io.bulk(block)?;
            ensure!(
                self.wait_event(|e| e.starts_with(&[0x14, 0x00, 0x00]))?,
                "the cooler stopped acknowledging data after {sent} bytes"
            );
            sent += part.len();
        }
        *stage = Stage::Sent;
        ensure!(
            self.end_write()?,
            "the cooler did not confirm the end of the file"
        );
        progress(sent);
        Ok(())
    }

    fn begin_write(
        &mut self,
        media: Media,
        slot: u8,
        progress: &mut impl FnMut(usize) -> bool,
        stage: &mut Stage,
    ) -> Result<()> {
        for attempt in 0..2 {
            if attempt > 0 {
                // The start event is lost now and then. Closing the operation and starting again
                // works, but only a confirmed end proves that it is closed.
                ensure!(
                    self.end_write()?,
                    "the cooler did not start or end the write"
                );
                *stage = Stage::Closed;
                sleep(RETRY_PAUSE);
                ensure!(progress(0), "cancelled");
            }
            self.request(&[0x72, 0x01, media.file_type(), slot])?;
            // Last chance to leave an older file alone.
            ensure!(progress(0), "cancelled");
            // From here the slot may hold anything, so the copy of its old file goes first.
            self.copies.forget(media, slot)?;
            self.pending.add(media, slot)?;
            *stage = Stage::Opening;
            if self.operate(0x01)? {
                *stage = Stage::Writing;
                return Ok(());
            }
        }
        bail!("the cooler never got ready to receive the file")
    }

    /// Ends a failed upload and describes the result. Deletes only what this upload wrote.
    fn clean_up(&mut self, media: Media, slot: u8, stage: Stage, was_used: bool) -> String {
        let name = media.name();
        let closed = match stage {
            Stage::Untouched => return format!("nothing was written to {name} slot {slot}"),
            Stage::Sent => {
                // The end may never have left this machine, so it is asked for once more.
                let _confirmed = self.end_write();
                return format!(
                    "{name} slot {slot} got the whole file but is unconfirmed; upload it again"
                );
            }
            Stage::Closed => true,
            Stage::Opening | Stage::Writing => self.end_write().unwrap_or(false),
        };
        if stage != Stage::Writing && was_used {
            return format!(
                "{name} slot {slot} may have lost its previous file; upload again, or check it with \
                 `ryujin show {name} {slot} --force`"
            );
        }
        let removed = closed
            && self.remove(media, slot).is_ok()
            && self
                .storage()
                .is_ok_and(|storage| !storage.is_used(media, slot))
            && self.pending.remove(media, slot).is_ok();
        if removed {
            format!("upload stopped, {name} slot {slot} is empty")
        } else {
            format!(
                "upload stopped and {name} slot {slot} may hold a partial file; delete it before showing it"
            )
        }
    }

    fn end_write(&mut self) -> Result<bool> {
        self.operate(0xFF)
    }

    /// Runs a storage operation on the selected slot and tells if the cooler confirmed it. A fast
    /// event takes the place of the reply in the cooler's output (the event then arrives twice), so
    /// only the event counts.
    fn operate(&mut self, operation: u8) -> Result<bool> {
        self.send(&[0x73, operation])?;
        // The second byte is 0, except after a removal, where it varies.
        self.wait_event(|e| match e {
            [0x13, status, op, ..] => *op == operation && (*status == 0 || operation == 0x03),
            _ => false,
        })
    }

    fn remove(&mut self, media: Media, slot: u8) -> Result<()> {
        self.request(&[0x72, 0x01, media.file_type(), slot])?;
        ensure!(
            self.operate(0x03)?,
            "the cooler did not confirm the removal"
        );
        Ok(())
    }

    pub fn delete(&mut self, media: Media, slot: u8) -> Result<()> {
        self.ensure_stored(media, slot)?;
        let on_screen = || {
            format!(
                "{} slot {slot} is on screen; show something else first",
                media.name()
            )
        };
        let before = self.screen()?;
        ensure!(
            media != Media::Gif || before != Screen::Gif(slot),
            on_screen()
        );
        let back = animation(before);
        let deleted = self.pause(back).and_then(|()| {
            let confirmed = self.remove(media, slot);
            // The table decides: the confirmation may be lost, and a picture on screen is confirmed
            // but stays stored.
            if self.storage()?.is_used(media, slot) {
                confirmed?;
                bail!(on_screen());
            }
            let _gone = self.copies.forget(media, slot);
            self.pending.remove(media, slot)
        });
        let name = media.name();
        match (deleted, self.resume(back)) {
            (Ok(()), screen) => screen.with_context(|| {
                format!("deleted {name} slot {slot}, but the screen could not be restored")
            }),
            (Err(error), Ok(())) => Err(error),
            (Err(error), Err(e)) => {
                bail!("{error:#}; the screen could not be restored: {e:#}")
            }
        }
    }

    /// Shows a page of text if there is an animation to bring back later. While a GIF plays, the
    /// cooler loses storage replies and events; the page also says what is going on.
    fn pause(&mut self, back: Option<Screen>) -> Result<()> {
        if back.is_some() {
            self.show_sensors(&[Line {
                label: "Storage".into(),
                value: "busy".into(),
            }])?;
        }
        Ok(())
    }

    fn resume(&mut self, back: Option<Screen>) -> Result<()> {
        match back {
            None => Ok(()),
            Some(Screen::Gif(slot)) if self.is_playable(Media::Gif, slot)? => {
                self.show(Media::Gif, slot)
            }
            Some(_) => self.show_rog(),
        }
    }
}

/// The screens that get in the way of the storage. The others stay as they are.
fn animation(screen: Screen) -> Option<Screen> {
    match screen {
        Screen::Gif(_) | Screen::Rog | Screen::Other(_) => Some(screen),
        Screen::Sensors | Screen::Clock | Screen::Picture => None,
    }
}

/// A cooler in memory that follows the documented handshakes and refuses what the real one
/// would: data outside a write, and everything after it is unplugged.
#[cfg(test)]
pub mod fake {
    use super::*;
    use crate::protocol::Report;

    #[derive(Default)]
    pub struct Fake {
        pub inbox: VecDeque<Vec<u8>>,
        pub commands: Vec<Vec<u8>>,
        pub gif: u32,
        pub jpg: u32,
        pub received: Vec<u8>,
        pub announced: u32,
        pub bulk_is_busy: bool,
        /// Bulk writes that work before one fails.
        pub fail_after_chunks: Option<usize>,
        /// The failed bulk write is a disconnection: nothing answers afterwards.
        pub unplug: bool,
        pub lose_begin_events: usize,
        /// Events of storage operations replace the reply, as measured on firmware 0108.
        pub events_replace_replies: bool,
        pub lose_end_events: usize,
        /// The lost start event shows up later, while the operation is being closed.
        pub late_begin_event: bool,
        /// The data block, counted from zero, whose acknowledgement is lost.
        pub lose_ack_of: Option<usize>,
        /// The storage table changes after this many reads: every GIF slot becomes used.
        pub fills_up_after: Option<usize>,
        pub waiting_ack: bool,
        pub refreshes: usize,
        /// Room left, 19224 KB unless given.
        pub free_kb: Option<u32>,
        /// The table (jpg, gif) as of the last refresh that raised its event.
        pub table: (u32, u32),
        /// The picture behind the slideshow, which cannot be deleted while it is shown.
        pub wallpaper: Option<u8>,
        /// An acknowledgement from nowhere arrives before the first block is sent.
        pub stale_ack: bool,
        /// Commands starting with these bytes get no reply, and do nothing.
        pub mute: Option<Vec<u8>>,
        pub selected: (u8, u8),
        pub screen: [u8; 3],
        pub chunks: usize,
        pub writing: bool,
        pub claimed: bool,
        pub gone: bool,
    }

    impl Fake {
        fn bits(&mut self) -> &mut u32 {
            if self.selected.0 == 0x02 {
                &mut self.gif
            } else {
                &mut self.jpg
            }
        }

        fn event(&mut self, bytes: &[u8]) {
            let event = [&[EVENT], bytes].concat();
            if self.events_replace_replies && bytes[0] == 0x13 {
                self.inbox.push_back(event.clone());
            }
            self.inbox.push_back(event);
        }

        fn playing(&self) -> bool {
            matches!(self.screen[0], 0x10 | 0x14)
        }

        fn on_screen(&self) -> bool {
            match self.selected {
                (0x02, slot) => self.screen == [0x10, 0x01, slot],
                (_, slot) => self.screen[0] == 0x1F && self.wallpaper == Some(slot),
            }
        }
    }

    impl Transport for Fake {
        fn send(&mut self, report: &Report) -> Result<()> {
            ensure!(!self.gone, "no such device");
            let p = report[1..].to_vec();
            self.commands.push(p.clone());
            // Another program's answer arrives first, as it does on the shared HID node.
            self.inbox.push_back(vec![0xEC, 0x1A, 0, 0]);
            if self.mute.as_ref().is_some_and(|m| p.starts_with(m)) {
                return Ok(());
            }
            let mut reply = vec![0; 64];
            reply[0] = 0xEC;
            reply[1] = match p[0] {
                0x82 => 0x02,
                0x99 => 0x19,
                0xD0 => 0x50,
                0xDC => 0x5C,
                0xF1 => 0x71,
                same => same,
            };
            match (p[0], p[1]) {
                (0xD0, _) => reply[5..8].copy_from_slice(&self.screen),
                (0xF1, _) => {
                    self.fills_up_after = self.fills_up_after.map(|n| n.saturating_sub(1));
                    reply[4..8].copy_from_slice(&32424u32.to_le_bytes());
                    reply[8..12].copy_from_slice(&self.free_kb.unwrap_or(19224).to_le_bytes());
                    reply[18..22].copy_from_slice(&self.table.0.to_le_bytes());
                    reply[23..27].copy_from_slice(&self.table.1.to_le_bytes());
                }
                (0x51, _) => self.screen = [p[1], p[2], p[3]],
                (0x60, 0x00) if p[2] == 0x01 => self.wallpaper = Some(p[4]),
                (0x72, _) => self.selected = (p[2], p[3]),
                (0x7F, _) => {
                    self.announced = u32::from_le_bytes([p[2], p[3], p[4], p[5]]);
                    reply[3..5].copy_from_slice(&4096u16.to_le_bytes());
                    if self.stale_ack {
                        self.event(&[0x14, 0, 0, 0]);
                    }
                }
                _ => {}
            }
            // As measured on firmware 0108: a playing GIF makes refreshes lose the reply, the event or both.
            let replaced = p[0] == 0x73 && self.events_replace_replies;
            let refresh = p[0] == 0x71 && self.screen[0] == 0x10;
            self.refreshes += usize::from(refresh);
            let (lose_reply, lose_event) = (
                refresh && self.refreshes % 4 >= 2,
                refresh && matches!(self.refreshes % 4, 1 | 2),
            );
            if !lose_reply && !replaced {
                self.inbox.push_back(reply);
            }
            let bit = 1 << self.selected.1;
            match (p[0], p[1]) {
                (0x71, _) if lose_event => {}
                (0x71, _) => {
                    if self.fills_up_after == Some(0) {
                        self.gif = 0xFFFF;
                    }
                    self.table = (self.jpg, self.gif);
                    self.event(&[0x12, 0, 0]);
                }
                (0x73, _) => assert!(!self.playing(), "storage was changed during an animation"),
                _ => {}
            }
            match (p[0], p[1]) {
                (0x73, 0x01) => {
                    // The slot counts as used from here on, even when the event is lost.
                    *self.bits() |= bit;
                    if self.lose_begin_events > 0 {
                        self.lose_begin_events -= 1;
                    } else {
                        self.writing = true;
                        self.event(&[0x13, 0, 0x01]);
                    }
                }
                (0x73, 0xFF) => {
                    self.writing = false;
                    if std::mem::take(&mut self.late_begin_event) {
                        self.event(&[0x13, 0, 0x01]);
                    }
                    if self.lose_end_events > 0 {
                        self.lose_end_events -= 1;
                    } else {
                        self.event(&[0x13, 0, 0xFF]);
                    }
                }
                (0x73, 0x03) => {
                    if !self.on_screen() {
                        *self.bits() &= !bit;
                    }
                    self.event(&[0x13, 0, 0x03]);
                }
                _ => {}
            }
            Ok(())
        }

        fn recv(&mut self, _timeout: Duration) -> Result<Option<Vec<u8>>> {
            ensure!(!self.gone, "no such device");
            let report = self.inbox.pop_front();
            if report
                .as_ref()
                .is_some_and(|r| r.starts_with(&[EVENT, 0x14]))
            {
                self.waiting_ack = false;
            }
            Ok(report)
        }

        fn claim_bulk(&mut self) -> Result<()> {
            ensure!(!self.bulk_is_busy, "the file interface is in use");
            self.claimed = true;
            Ok(())
        }

        fn bulk(&mut self, chunk: Vec<u8>) -> Result<()> {
            assert!(self.claimed && self.writing, "data outside a write");
            assert!(
                !self.waiting_ack,
                "a block was sent before the previous one was acknowledged"
            );
            assert_eq!(chunk.len(), 4096);
            if self.fail_after_chunks == Some(self.chunks) {
                self.gone = self.unplug;
                bail!("bulk write failed");
            }
            self.chunks += 1;
            self.received.extend(chunk);
            self.waiting_ack = true;
            let short = self.received.len() > self.announced as usize;
            if self.lose_ack_of != Some(self.chunks - 1) && !short {
                self.event(&[0x14, 0, 0, 0]);
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::Fake;
    use super::*;

    const DATA: &[u8] = &[7; 9000];

    fn cooler(fake: Fake) -> Cooler<Fake> {
        Cooler::new(fake)
    }

    fn put(
        c: &mut Cooler<Fake>,
        media: Media,
        slot: u8,
        data: &[u8],
        replace: bool,
        progress: impl FnMut(usize) -> bool,
    ) -> Result<()> {
        let file = Upload {
            media,
            slot,
            data,
            replace,
            show: false,
        };
        c.upload(&file, progress)
    }

    fn sent(c: &Cooler<Fake>, prefix: &[u8]) -> usize {
        c.io.commands
            .iter()
            .filter(|p| p.starts_with(prefix))
            .count()
    }

    /// The commands without their zero padding.
    fn transcript(c: &Cooler<Fake>) -> Vec<Vec<u8>> {
        let trim = |p: &Vec<u8>| p[..p.iter().rposition(|&b| b != 0).map_or(1, |i| i + 1)].to_vec();
        c.io.commands.iter().map(trim).collect()
    }

    #[test]
    fn an_upload_matches_the_captured_sequence() {
        let mut c = cooler(Fake {
            screen: [0x08, 0x00, 0x01],
            ..Fake::default()
        });
        let data: Vec<u8> = (0..70_000u32).map(|i| i as u8 | 1).collect();
        let mut last = 0;
        put(&mut c, Media::Gif, 5, &data, false, |n| {
            last = n;
            true
        })
        .unwrap();
        let expected: [&[u8]; 9] = [
            &[0x71, 0x01, 0x01],
            &[0xF1],
            &[0xD0],
            &[0x72, 0x01, 0x02, 0x05],
            &[0x73, 0x01],
            &[0x7F, 0x02, 0x00, 0x20, 0x01],
            &[0x73, 0xFF],
            &[0x71, 0x01, 0x01],
            &[0xF1],
        ];
        assert_eq!(transcript(&c), expected);
        assert_eq!(c.io.received.len(), 18 * 4096);
        assert_eq!(&c.io.received[..data.len()], &data[..]);
        assert!(
            c.io.received[data.len()..].iter().all(|&b| b == 0),
            "the last block is padded with zeros"
        );
        assert_eq!((last, c.io.gif, c.io.jpg), (18 * 4096, 1 << 5, 0));
    }

    #[test]
    fn keeps_a_copy_of_what_each_slot_holds() {
        let dir = std::env::temp_dir().join(format!("ryujin-cooler-copies-{}", std::process::id()));
        let with_copies = |fake| {
            let mut c = cooler(fake);
            c.copies = Copies::at(dir.clone());
            c
        };
        let mut c = with_copies(Fake::default());
        let copy = c.copies.path(Media::Gif, 6).unwrap();
        put(&mut c, Media::Gif, 6, DATA, false, |_| true).unwrap();
        assert_eq!(
            std::fs::read(&copy).unwrap(),
            DATA,
            "the file as sent, unpadded"
        );
        c.show_rog().unwrap();
        c.delete(Media::Gif, 6).unwrap();
        assert!(!copy.exists());
        // A failed replacement leaves no copy of a file the slot may no longer hold.
        let mut c = with_copies(Fake::default());
        put(&mut c, Media::Gif, 6, DATA, false, |_| true).unwrap();
        let mut c = with_copies(Fake {
            gif: 1 << 6,
            fail_after_chunks: Some(1),
            ..Fake::default()
        });
        assert!(put(&mut c, Media::Gif, 6, DATA, true, |_| true).is_err());
        assert!(!copy.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn retries_when_the_start_event_is_lost() {
        let mut c = cooler(Fake {
            lose_begin_events: 1,
            screen: [0x08, 0x00, 0x01],
            ..Fake::default()
        });
        put(&mut c, Media::Jpg, 0, b"data", false, |_| true).unwrap();
        let expected: [&[u8]; 5] = [
            &[0x72, 0x01, 0x01],
            &[0x73, 0x01],
            &[0x73, 0xFF],
            &[0x72, 0x01, 0x01],
            &[0x73, 0x01],
        ];
        assert_eq!(transcript(&c)[3..8], expected);
        assert_eq!(c.io.jpg, 1);
    }

    #[test]
    fn a_late_start_event_is_not_taken_for_the_next_one() {
        let mut c = cooler(Fake {
            lose_begin_events: 2,
            late_begin_event: true,
            ..Fake::default()
        });
        assert!(put(&mut c, Media::Gif, 9, DATA, false, |_| true).is_err());
        assert!(c.io.received.is_empty());
    }

    #[test]
    fn an_event_is_enough_when_it_replaces_the_reply() {
        let mut c = cooler(Fake {
            events_replace_replies: true,
            ..Fake::default()
        });
        put(&mut c, Media::Gif, 9, DATA, false, |_| true).unwrap();
        assert_eq!(c.io.gif, 1 << 9);
        c.delete(Media::Gif, 9).unwrap();
        assert_eq!(c.io.gif, 0);
    }

    #[test]
    fn waits_for_every_block_to_be_acknowledged() {
        let mut c = cooler(Fake {
            lose_ack_of: Some(1),
            ..Fake::default()
        });
        let error = format!(
            "{:#}",
            put(&mut c, Media::Gif, 9, DATA, false, |_| true).unwrap_err()
        );
        assert!(error.contains("after 4096 bytes"), "{error}");
        assert_eq!((c.io.received.len(), c.io.gif), (2 * 4096, 0));
    }

    #[test]
    fn a_used_slot_needs_permission_even_if_it_looked_free_before() {
        let mut c = cooler(Fake {
            fills_up_after: Some(1),
            ..Fake::default()
        });
        assert_eq!(c.storage().unwrap().first_free(Media::Gif), Some(0));
        assert!(put(&mut c, Media::Gif, 0, DATA, false, |_| true).is_err());
        assert_eq!(sent(&c, &[0x72]) + sent(&c, &[0x73]) + sent(&c, &[0x51]), 0);
    }

    #[test]
    fn replaces_a_playing_gif_when_allowed() {
        let mut c = cooler(Fake {
            gif: 0b10,
            ..Fake::default()
        });
        c.show(Media::Gif, 1).unwrap();
        put(&mut c, Media::Gif, 1, DATA, true, |_| true).unwrap();
        assert_eq!((c.screen().unwrap(), c.io.gif), (Screen::Gif(1), 0b10));
    }

    #[test]
    fn a_failed_upload_leaves_the_slot_empty() {
        for fail_after_chunks in [Some(0), Some(1)] {
            let mut c = cooler(Fake {
                fail_after_chunks,
                gif: 1,
                ..Fake::default()
            });
            let error = format!(
                "{:#}",
                put(&mut c, Media::Gif, 9, DATA, false, |_| true).unwrap_err()
            );
            assert!(
                error.contains("slot 9 is empty") && error.contains("bulk write failed"),
                "{error}"
            );
            assert_eq!(c.io.gif, 1, "the other slots are untouched");
        }
        let mut c = cooler(Fake::default());
        let error = format!(
            "{:#}",
            put(&mut c, Media::Gif, 3, DATA, false, |n| n == 0).unwrap_err()
        );
        assert!(
            error.contains("cancelled") && error.contains("slot 3 is empty"),
            "{error}"
        );
        assert_eq!(c.io.gif, 0);
    }

    #[test]
    fn unplugging_is_reported_as_a_possible_partial_file() {
        let mut c = cooler(Fake {
            fail_after_chunks: Some(1),
            unplug: true,
            ..Fake::default()
        });
        let error = format!(
            "{:#}",
            put(&mut c, Media::Gif, 9, DATA, false, |_| true).unwrap_err()
        );
        assert!(error.contains("may hold a partial file"), "{error}");
    }

    #[test]
    fn a_replacement_that_never_started_keeps_the_old_file() {
        let used = 1 << 4;
        // The file pipe is taken: not even the screen changes.
        let mut c = cooler(Fake {
            bulk_is_busy: true,
            gif: used,
            ..Fake::default()
        });
        assert!(put(&mut c, Media::Gif, 4, DATA, true, |_| true).is_err());
        assert!(c.io.commands.is_empty());
        // Cancelled before the start.
        let mut c = cooler(Fake {
            gif: used,
            ..Fake::default()
        });
        assert!(put(&mut c, Media::Gif, 4, DATA, true, |_| false).is_err());
        assert!(c.io.commands.is_empty());
        // Cancelled while the storage table was being read.
        let mut c = cooler(Fake {
            gif: used,
            ..Fake::default()
        });
        let mut asked = 0;
        let cancel_later = |_| {
            asked += 1;
            asked < 2
        };
        assert!(put(&mut c, Media::Gif, 4, DATA, true, cancel_later).is_err());
        assert_eq!((c.io.gif, sent(&c, &[0x73])), (used, 0));
        // No answer to the slot selection, or to the start.
        for mute in [vec![0x72], vec![0x73, 0x01]] {
            let mut c = cooler(Fake {
                mute: Some(mute),
                gif: used,
                ..Fake::default()
            });
            assert!(put(&mut c, Media::Gif, 4, DATA, true, |_| true).is_err());
            assert_eq!(
                (c.io.gif, sent(&c, &[0x73, 0x03])),
                (used, 0),
                "never deletes the old file"
            );
        }
    }

    #[test]
    fn a_complete_file_is_not_deleted_for_a_lost_confirmation() {
        let mut c = cooler(Fake {
            lose_end_events: 1,
            ..Fake::default()
        });
        let error = format!(
            "{:#}",
            put(&mut c, Media::Gif, 9, DATA, false, |_| true).unwrap_err()
        );
        assert!(error.contains("unconfirmed"), "{error}");
        assert_eq!((c.io.gif, sent(&c, &[0x73, 0x03])), (1 << 9, 0));
    }

    #[test]
    fn nothing_is_deleted_when_the_write_did_not_close() {
        let mut c = cooler(Fake {
            fail_after_chunks: Some(1),
            lose_end_events: 1,
            ..Fake::default()
        });
        let error = format!(
            "{:#}",
            put(&mut c, Media::Gif, 9, DATA, false, |_| true).unwrap_err()
        );
        assert!(error.contains("may hold a partial file"), "{error}");
        assert_eq!(sent(&c, &[0x73, 0x03]), 0);
        assert!(c.storage().unwrap().is_used(Media::Gif, 9));
        assert!(!c.is_playable(Media::Gif, 9).unwrap());
        let refused = c.show(Media::Gif, 9).unwrap_err().to_string();
        assert!(refused.contains("--force"), "{refused}");
        // Each way out makes the slot normal again.
        c.show_anyway(Media::Gif, 9).unwrap();
        assert!(c.is_playable(Media::Gif, 9).unwrap());
        c.pending.add(Media::Gif, 9).unwrap();
        c.show_rog().unwrap();
        c.delete(Media::Gif, 9).unwrap();
        assert!(!c.pending.contains(Media::Gif, 9).unwrap());
    }

    #[test]
    fn needs_room_for_the_padded_file() {
        for (free_kb, fits) in [(12, true), (11, false)] {
            let mut c = cooler(Fake {
                free_kb: Some(free_kb),
                ..Fake::default()
            });
            assert_eq!(
                put(&mut c, Media::Gif, 0, DATA, false, |_| true).is_ok(),
                fits
            );
            let touched = [0x52, 0x72, 0x73].iter().any(|&id| sent(&c, &[id]) > 0);
            assert_eq!(touched, fits);
        }
    }

    #[test]
    fn an_old_acknowledgement_does_not_count_for_the_next_block() {
        let mut c = cooler(Fake {
            stale_ack: true,
            lose_ack_of: Some(0),
            ..Fake::default()
        });
        let error = put(&mut c, Media::Gif, 9, DATA, false, |_| true).unwrap_err();
        assert!(format!("{error:#}").contains("after 0 bytes"), "{error:#}");
    }

    #[test]
    fn the_last_block_needs_its_acknowledgement_too() {
        let mut c = cooler(Fake {
            lose_ack_of: Some(2),
            ..Fake::default()
        });
        let error = put(&mut c, Media::Gif, 9, DATA, false, |_| true).unwrap_err();
        assert!(
            format!("{error:#}").contains("after 8192 bytes"),
            "{error:#}"
        );
    }

    #[test]
    fn does_not_start_again_while_a_write_may_be_open() {
        let mut c = cooler(Fake {
            lose_begin_events: 1,
            lose_end_events: 1,
            ..Fake::default()
        });
        assert!(put(&mut c, Media::Gif, 9, DATA, false, |_| true).is_err());
        assert_eq!(sent(&c, &[0x73, 0x01]), 1);
    }

    #[test]
    fn a_write_is_closed_once_when_cancelled_between_attempts() {
        let mut c = cooler(Fake {
            lose_begin_events: 1,
            ..Fake::default()
        });
        let mut asked = 0;
        let cancel = |_| {
            asked += 1;
            asked < 3
        };
        assert!(put(&mut c, Media::Gif, 9, DATA, false, cancel).is_err());
        assert_eq!((sent(&c, &[0x73, 0x01]), sent(&c, &[0x73, 0xFF])), (1, 1));
        assert_eq!(c.io.gif, 0);
    }

    #[test]
    fn leaves_the_sensor_page_and_the_clock_alone() {
        for screen in [[0x21, 0, 0], [0x08, 0, 1]] {
            let mut c = cooler(Fake {
                gif: 1,
                screen,
                ..Fake::default()
            });
            put(&mut c, Media::Gif, 0, DATA, true, |_| true).unwrap();
            c.delete(Media::Gif, 0).unwrap();
            assert_eq!(
                (c.io.screen, sent(&c, &[0x51]), sent(&c, &[0x52])),
                (screen, 0, 0)
            );
        }
    }

    #[test]
    fn a_picture_on_screen_can_be_replaced_but_not_deleted() {
        let mut c = cooler(Fake {
            jpg: 0b11,
            ..Fake::default()
        });
        c.show(Media::Jpg, 1).unwrap();
        assert!(
            c.delete(Media::Jpg, 1)
                .unwrap_err()
                .to_string()
                .contains("on screen")
        );
        assert_eq!((c.io.jpg, c.screen().unwrap()), (0b11, Screen::Picture));
        c.delete(Media::Jpg, 0).unwrap();
        assert_eq!((c.io.jpg, c.screen().unwrap()), (0b10, Screen::Picture));
        put(&mut c, Media::Jpg, 1, DATA, true, |_| true).unwrap();
        assert_eq!((c.io.jpg, c.screen().unwrap()), (0b10, Screen::Rog));
    }

    #[test]
    fn a_damaged_gif_does_not_come_back_on_screen() {
        let mut c = cooler(Fake {
            gif: 1,
            fail_after_chunks: Some(1),
            lose_end_events: 1,
            ..Fake::default()
        });
        c.show(Media::Gif, 0).unwrap();
        assert!(put(&mut c, Media::Gif, 0, DATA, true, |_| true).is_err());
        assert_eq!((c.io.gif, c.screen().unwrap()), (1, Screen::Rog));
    }

    #[test]
    fn never_selects_an_empty_slot() {
        let mut c = cooler(Fake {
            gif: 0b1,
            ..Fake::default()
        });
        for (media, slot) in [(Media::Gif, 5), (Media::Jpg, 0), (Media::Gif, 99)] {
            assert!(c.show(media, slot).is_err());
        }
        assert_eq!(sent(&c, &[0x51]) + sent(&c, &[0x5D]) + sent(&c, &[0x60]), 0);
    }

    #[test]
    fn selects_stored_files_with_the_verified_commands() {
        let mut c = cooler(Fake {
            gif: 0b100,
            jpg: 0b1000,
            ..Fake::default()
        });
        c.show(Media::Gif, 2).unwrap();
        assert_eq!(
            transcript(&c)[2..4],
            [vec![0x5D, 0, 1, 0x10, 1, 2, 5], vec![0x51, 0x10, 1, 2]]
        );
        assert_eq!(c.screen().unwrap(), Screen::Gif(2));

        c.show_clock(true).unwrap();
        c.io.commands.clear();
        c.show(Media::Jpg, 3).unwrap();
        let t = transcript(&c);
        assert_eq!(
            t[2],
            [0x60, 0, 1, 0x10, 3],
            "the background command picks the picture"
        );
        assert!(
            t[3..9]
                .iter()
                .enumerate()
                .all(|(i, p)| p[..4] == [0x60, 0, 2, i as u8]),
            "old text is cleared"
        );
        assert_eq!(t[9..11], [vec![0x5D, 0, 1, 4, 0, 3, 5], vec![0x51, 0x1F]]);
    }

    #[test]
    fn refuses_to_delete_what_is_on_screen() {
        let mut c = cooler(Fake {
            gif: 0b11,
            ..Fake::default()
        });
        c.show(Media::Gif, 1).unwrap();
        assert!(
            c.delete(Media::Gif, 1)
                .unwrap_err()
                .to_string()
                .contains("on screen")
        );
        assert_eq!((c.io.gif, c.screen().unwrap()), (0b11, Screen::Gif(1)));
        c.show_rog().unwrap();
        c.delete(Media::Gif, 1).unwrap();
        assert_eq!(c.io.gif, 1);
    }

    #[test]
    fn pauses_animations_to_change_the_storage() {
        let mut c = cooler(Fake {
            gif: 0b111,
            ..Fake::default()
        });
        c.show(Media::Gif, 0).unwrap();
        c.delete(Media::Gif, 2).unwrap();
        assert_eq!((c.io.gif, c.screen().unwrap()), (0b011, Screen::Gif(0)));
        put(&mut c, Media::Gif, 9, DATA, false, |_| true).unwrap();
        assert_eq!(c.screen().unwrap(), Screen::Gif(0));
    }

    #[test]
    fn reads_the_storage_table_while_a_gif_plays() {
        let mut c = cooler(Fake {
            gif: 0b101,
            ..Fake::default()
        });
        c.show(Media::Gif, 2).unwrap();
        for slot in 3..12 {
            // The table changes every time, so an old one is noticed.
            c.io.gif = 0b101 | 1 << slot;
            assert_eq!(c.storage().unwrap().used(Media::Gif), [0, 2, slot]);
        }
    }

    #[test]
    fn draws_the_sensor_page_and_updates_it_in_place() {
        let mut c = cooler(Fake::default());
        let line = Line {
            label: "CPU".into(),
            value: "48".into(),
        };
        c.show_sensors(&[line.clone(), line.clone()]).unwrap();
        let order: Vec<_> = c.io.commands.iter().map(|p| (p[0], p[1])).collect();
        assert_eq!(
            order,
            [
                (0x52, 0x82),
                (0x53, 0),
                (0x53, 1),
                (0x52, 0x02),
                (0x51, 0x21),
                (0xD0, 0)
            ]
        );
        assert_eq!(c.io.commands[3][2], 1, "line count minus one");
        c.io.commands.clear();
        c.update_sensor(1, &line).unwrap();
        assert_eq!((c.io.commands.len(), sent(&c, &[0x53, 1])), (1, 1));
        assert!(c.show_sensors(&[]).is_err());
    }

    #[test]
    fn never_sends_a_pump_or_fan_duty() {
        let mut c = cooler(Fake {
            gif: 1,
            ..Fake::default()
        });
        c.coolant().unwrap();
        c.show(Media::Gif, 0).unwrap();
        c.show_clock(true).unwrap();
        put(&mut c, Media::Jpg, 0, b"x", false, |_| true).unwrap();
        c.show(Media::Jpg, 0).unwrap();
        assert_eq!((sent(&c, &[0x1A]), sent(&c, &[0x21])), (0, 0));
    }
}
