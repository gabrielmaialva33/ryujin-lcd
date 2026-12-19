//! `ryujin-app --tray`: an icon in the panel's tray (StatusNotifierItem) with the coolant reading,
//! which opens the window. It only reads the cooler, and skips a reading while another program
//! holds the cooler's lock.

use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use ksni::blocking::TrayMethods;
use ksni::menu::StandardItem;
use ksni::{Icon, MenuItem, ToolTip};
use ryujin_lcd::cooler::Cooler;
use ryujin_lcd::protocol::{Coolant, Screen};

use crate::screen_name;

const EVERY: Duration = Duration::from_secs(10);

enum Reading {
    Waiting,
    Offline(String),
    Seen { coolant: Coolant, screen: Screen },
}

struct Tray {
    reading: Reading,
    window: Option<Child>,
    icons: Vec<Icon>,
}

impl Tray {
    fn lines(&self) -> Vec<String> {
        match &self.reading {
            Reading::Waiting => vec!["Reading the cooler…".into()],
            Reading::Offline(error) => vec!["Cooler not found".into(), error.clone()],
            Reading::Seen { coolant, screen } => vec![
                format!("Coolant {:.1} °C", coolant.temperature),
                format!(
                    "Pump {} rpm, pump fan {} rpm",
                    coolant.pump_rpm, coolant.fan_rpm
                ),
                format!("On the panel: {}", screen_name(*screen)),
            ],
        }
    }

    fn open(&mut self) {
        if let Some(window) = &mut self.window
            && matches!(window.try_wait(), Ok(None))
        {
            // Already open: bring it forward where the compositor offers a way to.
            let _ignored = Command::new("hyprctl")
                .args(["dispatch", "focuswindow", "class:^(ryujin-app)$"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            return;
        }
        self.window = std::env::current_exe()
            .and_then(|exe| Command::new(exe).spawn())
            .ok();
    }
}

impl ksni::Tray for Tray {
    const MENU_ON_ACTIVATE: bool = false;

    fn id(&self) -> String {
        "ryujin-app".into()
    }

    fn title(&self) -> String {
        "Ryujin LCD".into()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        self.icons.clone()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "Ryujin LCD".into(),
            description: self.lines().join("\n"),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.open();
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut items: Vec<MenuItem<Self>> = self
            .lines()
            .into_iter()
            .map(|label| {
                StandardItem {
                    label,
                    enabled: false,
                    ..Default::default()
                }
                .into()
            })
            .collect();
        items.push(MenuItem::Separator);
        items.push(
            StandardItem {
                label: "Open Ryujin LCD".into(),
                activate: Box::new(|tray: &mut Self| tray.open()),
                ..Default::default()
            }
            .into(),
        );
        items.push(
            StandardItem {
                label: "Quit".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|_| std::process::exit(0)),
                ..Default::default()
            }
            .into(),
        );
        items
    }
}

/// None when another program holds the cooler: the last reading stays.
fn read() -> Option<Reading> {
    let result = (|| -> Result<Option<Reading>> {
        let mut cooler = Cooler::open()?;
        if !cooler.io().try_lock()? {
            return Ok(None);
        }
        Ok(Some(Reading::Seen {
            coolant: cooler.coolant()?,
            screen: cooler.screen()?,
        }))
    })();
    result.unwrap_or_else(|e| Some(Reading::Offline(format!("{e:#}"))))
}

/// The tray protocol wants ARGB in network byte order.
fn icons() -> Vec<Icon> {
    [
        &include_bytes!("../assets/icon-32.png")[..],
        &include_bytes!("../assets/icon-64.png")[..],
    ]
    .into_iter()
    .filter_map(|png| image::load_from_memory(png).ok())
    .map(|picture| {
        let picture = picture.into_rgba8();
        let (width, height) = picture.dimensions();
        let data = picture
            .pixels()
            .flat_map(|p| [p[3], p[0], p[1], p[2]])
            .collect();
        Icon {
            width: width as i32,
            height: height as i32,
            data,
        }
    })
    .collect()
}

pub fn run() -> Result<()> {
    let tray = Tray {
        reading: Reading::Waiting,
        window: None,
        icons: icons(),
    };
    let handle = tray
        .spawn()
        .context("no system tray found; the panel needs a StatusNotifier tray, such as Waybar's")?;
    loop {
        if let Some(reading) = read()
            && handle
                .update(move |tray: &mut Tray| tray.reading = reading)
                .is_none()
        {
            // The tray was shut down.
            return Ok(());
        }
        thread::sleep(EVERY);
    }
}
