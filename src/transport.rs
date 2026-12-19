//! The two USB pipes of the cooler: HID reports (hidraw) and bulk file data.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use nusb::MaybeFuture;
use nusb::transfer::{Bulk, Out};
use rustix::event::{PollFd, PollFlags, Timespec, poll};

use crate::protocol::{Report, VENDOR_ID, model_name};

const BULK_OUT: u8 = 0x01;
const BULK_TIMEOUT: Duration = Duration::from_secs(5);

/// What the protocol needs from the hardware. Tests replace it with a simulated cooler.
pub trait Transport {
    fn send(&mut self, report: &Report) -> Result<()>;
    /// Next input report, or `None` when `timeout` passes without one.
    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>>;
    /// Reserves the file pipe, so an upload that cannot send data fails before it starts.
    fn claim_bulk(&mut self) -> Result<()>;
    fn bulk(&mut self, chunk: Vec<u8>) -> Result<()>;
}

/// Where a supported cooler is plugged in.
#[derive(Debug, PartialEq)]
pub struct Location {
    pub model: &'static str,
    pub hidraw: PathBuf,
    bus: u8,
    address: u8,
}

impl Location {
    pub fn find() -> Result<Self> {
        let mut nodes: Vec<_> = fs::read_dir("/sys/class/hidraw")
            .context("cannot list HID devices")?
            .filter_map(|e| e.ok())
            .collect();
        nodes.sort_by_key(|e| e.file_name());
        for node in nodes {
            let Ok(device) = fs::canonicalize(node.path().join("device")) else {
                continue;
            };
            if let Some((model, bus, address)) = usb_parent(&device) {
                let hidraw = Path::new("/dev").join(node.file_name());
                return Ok(Self {
                    model,
                    hidraw,
                    bus,
                    address,
                });
            }
        }
        bail!("no ROG Ryujin III found (is its USB cable connected?)")
    }
}

/// Walks up from a HID device to the USB device that owns it.
fn usb_parent(device: &Path) -> Option<(&'static str, u8, u8)> {
    let attr =
        |dir: &Path, name: &str| Some(fs::read_to_string(dir.join(name)).ok()?.trim().to_owned());
    device.ancestors().find_map(|dir| {
        let vendor = u16::from_str_radix(&attr(dir, "idVendor")?, 16).ok()?;
        let product = u16::from_str_radix(&attr(dir, "idProduct")?, 16).ok()?;
        if vendor != VENDOR_ID {
            return None;
        }
        let model = model_name(product)?;
        Some((
            model,
            attr(dir, "busnum")?.parse().ok()?,
            attr(dir, "devnum")?.parse().ok()?,
        ))
    })
}

pub struct Usb {
    hid: File,
    location: Location,
    bulk: Option<nusb::Endpoint<Bulk, Out>>,
}

impl Usb {
    pub fn open() -> Result<Self> {
        let location = Location::find()?;
        let hid = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
            .open(&location.hidraw)
            .with_context(|| {
                format!(
                    "cannot open {} (see the udev rule in the README)",
                    location.hidraw.display()
                )
            })?;
        // Device names are reused after a replug; make sure this one still is the cooler.
        ensure!(
            Location::find()? == location,
            "the cooler was reconnected, try again"
        );
        Ok(Self {
            hid,
            location,
            bulk: None,
        })
    }

    pub fn model(&self) -> &'static str {
        self.location.model
    }

    /// The lock is on the HID node, so it holds for every user and session.
    pub fn lock(&self) -> Result<()> {
        self.hid.lock().context("cannot lock the cooler")
    }

    /// False when another `ryujin` is using the cooler.
    pub fn try_lock(&self) -> Result<bool> {
        match self.hid.try_lock() {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(e)) => Err(e).context("cannot lock the cooler"),
        }
    }

    pub fn unlock(&self) -> Result<()> {
        self.hid.unlock().context("cannot unlock the cooler")
    }

    /// The file pipe is claimed on the first upload only, so display commands never touch it.
    fn open_bulk(&self) -> Result<nusb::Endpoint<Bulk, Out>> {
        let device = nusb::list_devices()
            .wait()?
            .find(|d| {
                d.vendor_id() == VENDOR_ID
                    && d.busnum() == self.location.bus
                    && d.device_address() == self.location.address
            })
            .context("the cooler left the USB bus")?;
        let interface = device
            .open()
            .wait()
            .context("cannot open the USB device (see the udev rule in the README)")?
            .claim_interface(0)
            .wait()
            .context("the file interface is in use by another program")?;
        Ok(interface.endpoint::<Bulk, Out>(BULK_OUT)?)
    }
}

impl Transport for Usb {
    fn send(&mut self, report: &Report) -> Result<()> {
        let written = self.hid.write(report).context("HID write failed")?;
        ensure!(
            written == report.len(),
            "short HID write: {written}/{} bytes",
            report.len()
        );
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>> {
        let timeout = Timespec {
            tv_sec: timeout.as_secs() as i64,
            tv_nsec: timeout.subsec_nanos().into(),
        };
        let ready = match poll(&mut [PollFd::new(&self.hid, PollFlags::IN)], Some(&timeout)) {
            Err(rustix::io::Errno::INTR) => 0,
            other => other.context("HID poll failed")?,
        };
        if ready == 0 {
            return Ok(None);
        }
        let mut buf = [0; 65];
        match self.hid.read(&mut buf) {
            Ok(0) => bail!("the cooler disconnected"),
            Ok(n) => Ok(Some(buf[..n].to_vec())),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                Ok(None)
            }
            Err(e) => Err(e).context("HID read failed"),
        }
    }

    fn claim_bulk(&mut self) -> Result<()> {
        if self.bulk.is_none() {
            self.bulk = Some(self.open_bulk()?);
        }
        Ok(())
    }

    fn bulk(&mut self, chunk: Vec<u8>) -> Result<()> {
        let endpoint = self
            .bulk
            .as_mut()
            .context("the file pipe was not claimed")?;
        let expected = chunk.len();
        let done = endpoint.transfer_blocking(chunk.into(), BULK_TIMEOUT);
        done.status.context("bulk write failed")?;
        ensure!(
            done.actual_len == expected,
            "short bulk write: {}/{expected} bytes",
            done.actual_len
        );
        Ok(())
    }
}
