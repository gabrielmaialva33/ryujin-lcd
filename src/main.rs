use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use ryujin_lcd::config::{self, Config, Mode};
use ryujin_lcd::cooler::{Cooler, Upload};
use ryujin_lcd::protocol::{Media, SLOTS, Screen};
use ryujin_lcd::transport::Transport;
use ryujin_lcd::{daemon, lock, media};

/// Drives the LCD of the ASUS ROG Ryujin III.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Model, coolant, pump, what is on screen and what is stored
    Status,
    /// Show the built-in ROG animation
    Rog,
    /// Show a stored GIF or picture
    Show {
        media: Media,
        slot: u8,
        /// Show it even if its upload did not finish
        #[arg(long)]
        force: bool,
    },
    /// Show the clock
    Clock {
        /// 12-hour clock with AM/PM
        #[arg(long)]
        h12: bool,
    },
    /// Convert a GIF or picture, store it in the cooler and show it
    Upload {
        file: PathBuf,
        /// Slot to use; the first empty one by default
        #[arg(long)]
        slot: Option<u8>,
        /// Replace what is stored in --slot
        #[arg(long, requires = "slot")]
        force: bool,
        /// Store it without showing it
        #[arg(long)]
        no_show: bool,
    },
    /// Delete a stored GIF or picture
    Delete { media: Media, slot: u8 },
    /// Set the backlight, 0 to 100
    Brightness { percent: u8 },
    /// Keep running: live sensors, always or only while the machine is hot
    Run {
        /// Overrides the mode of the configuration file
        #[arg(long)]
        mode: Option<Mode>,
    },
    /// Print the default configuration and where it goes
    Config,
}

fn main() -> Result<()> {
    let command = Cli::parse().command;
    match command {
        Command::Run { mode } => {
            let mut config = Config::load()?;
            config.mode = mode.unwrap_or(config.mode);
            return daemon::run(config, &stop_signal()?);
        }
        Command::Config => {
            eprintln!("# save as {}", Config::path()?.display());
            print!("{}", config::DEFAULT);
            return Ok(());
        }
        _ => {}
    }

    // Converting can take a while and needs no cooler, so it happens before taking the lock.
    let converted = match &command {
        Command::Upload { file, .. } => Some(media::prepare(file)?),
        _ => None,
    };
    let mut cooler = Cooler::open()?;
    let model = cooler.io().model();
    cooler.io().lock()?;
    match command {
        Command::Status => return status(model, &mut cooler),
        Command::Brightness { percent } => return cooler.set_brightness(percent),
        Command::Delete { media, slot } => {
            // It takes a second. Ctrl-C waits for it, so the screen always comes back.
            let _finish_first = stop_signal()?;
            return cooler.delete(media, slot);
        }
        Command::Rog => cooler.show_rog()?,
        Command::Show {
            media,
            slot,
            force: true,
        } => cooler.show_anyway(media, slot)?,
        Command::Show { media, slot, .. } => cooler.show(media, slot)?,
        Command::Clock { h12 } => cooler.show_clock(!h12)?,
        Command::Upload {
            slot,
            force,
            no_show,
            ..
        } => {
            let (media, data) = converted.context("nothing to upload")?;
            upload(&mut cooler, media, &data, slot, force, !no_show)?;
            if no_show {
                return Ok(());
            }
        }
        Command::Run { .. } | Command::Config => unreachable!("handled above"),
    }
    if lock::daemon_is_active() {
        eprintln!(
            "note: `ryujin run` is active and will take the screen back within a minute or so"
        );
    }
    Ok(())
}

/// Receives a message on Ctrl-C, SIGTERM or SIGHUP.
fn stop_signal() -> Result<Receiver<()>> {
    let (tx, rx) = channel();
    ctrlc::set_handler(move || {
        let _ = tx.send(());
    })?;
    Ok(rx)
}

fn status<T: Transport>(model: &str, cooler: &mut Cooler<T>) -> Result<()> {
    let firmware = cooler.firmware()?;
    let coolant = cooler.coolant()?;
    let brightness = cooler.brightness()?;
    let screen = match cooler.screen()? {
        Screen::Rog => "ROG animation".into(),
        Screen::Gif(slot) => format!("gif {slot}"),
        Screen::Picture => "stored picture".into(),
        Screen::Clock => "clock".into(),
        Screen::Sensors => "sensors".into(),
        Screen::Other(kind) => format!("unknown ({kind:02X})"),
    };
    let storage = cooler.storage()?;
    println!("{model} ({firmware})");
    println!("water      {:.1} °C", coolant.temperature);
    println!("pump       {} RPM", coolant.pump_rpm);
    println!("pump fan   {} RPM", coolant.fan_rpm);
    println!("screen     {screen}, brightness {brightness}%");
    for media in [Media::Gif, Media::Jpg] {
        println!("{}        {:?}", media.name(), storage.used(media));
    }
    println!("free       {} of {} KB", storage.free_kb, storage.total_kb);
    Ok(())
}

fn upload<T: Transport>(
    cooler: &mut Cooler<T>,
    media: Media,
    data: &[u8],
    slot: Option<u8>,
    replace: bool,
    show: bool,
) -> Result<()> {
    let storage = cooler.storage()?;
    let slot = match slot {
        Some(slot) if slot >= SLOTS => bail!("slots go from 0 to {}", SLOTS - 1),
        Some(slot) => slot,
        None => storage
            .first_free(media)
            .with_context(|| format!("every {} slot is in use", media.name()))?,
    };
    let file = Upload {
        media,
        slot,
        data,
        replace,
        show,
    };
    let kb = file.stored_kb();
    let stop = stop_signal()?;
    let mut terminal = std::io::stderr();
    let live = terminal.is_terminal();
    // The terminal may close halfway; that must not stop the upload from being finished or undone.
    let result = cooler.upload(&file, |sent| {
        if live {
            let _ = write!(
                terminal,
                "\r{} {slot}: {}% of {kb} KB",
                media.name(),
                sent * 100 / file.stored_size()
            );
            let _ = terminal.flush();
        }
        stop.try_recv().is_err()
    });
    if live {
        let _ = writeln!(std::io::stderr());
    }
    result?;
    // A closed pipe is no reason to fail: everything is done.
    let _ = writeln!(
        std::io::stdout(),
        "stored in {} slot {slot} ({kb} KB)",
        media.name()
    );
    Ok(())
}
