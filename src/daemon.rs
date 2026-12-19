//! `ryujin run`: keeps the screen fed and picks what it shows.

use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;

use crate::config::{Config, Hot, LineConfig, Mode};
use crate::cooler::Cooler;
use crate::lock;
use crate::protocol::{Line, Media, Screen};
use crate::sensors::{Reading, Sensor, Sensors};
use crate::transport::{Transport, Usb};

/// How often the panel is asked what it shows between switches to and from the sensor page.
const CHECK_EVERY: Duration = Duration::from_secs(30);
const RETRY_AFTER: Duration = Duration::from_secs(5);

/// Decides between hot and cool, ignoring short spikes.
struct Thermostat {
    limits: Hot,
    hot: bool,
    cpu_over: bool,
    water_over: bool,
    changing_since: Option<Instant>,
}

impl Thermostat {
    fn new(limits: Hot) -> Self {
        Self {
            limits,
            hot: false,
            cpu_over: false,
            water_over: false,
            changing_since: None,
        }
    }

    /// Only a current reading can heat up. Once hot, a sensor without a reading keeps its last
    /// verdict: a lost sensor is not a cool one.
    fn update(&mut self, cpu: Option<f64>, water: Option<f64>, now: Instant) -> bool {
        let margin = if self.hot { self.limits.margin } else { 0.0 };
        let over = |value: Option<f64>, limit: f64, before: bool| match value {
            Some(v) => v >= limit - margin,
            None => self.hot && before,
        };
        self.cpu_over = over(cpu, self.limits.cpu, self.cpu_over);
        self.water_over = over(water, self.limits.water, self.water_over);
        let hot = self.cpu_over || self.water_over;
        if hot == self.hot {
            self.changing_since = None;
        } else {
            let since = *self.changing_since.get_or_insert(now);
            if now.duration_since(since) >= Duration::from_secs(self.limits.hold) {
                self.hot = hot;
                self.changing_since = None;
            }
        }
        self.hot
    }

    /// Time without readings does not count towards `hold`.
    fn interrupt(&mut self) {
        self.changing_since = None;
    }
}

/// What is on the panel, as far as this program knows.
#[derive(Debug, PartialEq)]
enum Shown {
    Unknown,
    Idle(Screen),
    Sensors(Vec<Line>),
}

struct Display {
    idle_gif: Option<u8>,
    /// A screen picked while cool, remembered even while the sensor page covers it.
    adopted: Option<Screen>,
    shown: Shown,
    checked: Instant,
}

impl Display {
    fn new(idle_gif: Option<u8>) -> Self {
        Self {
            idle_gif,
            adopted: None,
            shown: Shown::Unknown,
            checked: Instant::now(),
        }
    }

    fn try_idle<T: Transport>(&mut self, cooler: &mut Cooler<T>, screen: Screen) -> Result<bool> {
        match screen {
            Screen::Rog => cooler.show_rog()?,
            // The panel reports neither the clock format nor the slot of a picture.
            Screen::Clock => cooler.show_clock(true)?,
            Screen::Gif(slot) if cooler.is_playable(Media::Gif, slot)? => {
                cooler.show(Media::Gif, slot)?;
            }
            _ => return Ok(false),
        }
        self.shown = Shown::Idle(screen);
        Ok(true)
    }

    fn idle<T: Transport>(&mut self, cooler: &mut Cooler<T>) -> Result<()> {
        if let Some(screen) = self.adopted
            && self.try_idle(cooler, screen)?
        {
            return Ok(());
        }
        self.adopted = None;
        if let Some(slot) = self.idle_gif {
            if self.try_idle(cooler, Screen::Gif(slot))? {
                return Ok(());
            }
            eprintln!("gif slot {slot} is empty or incomplete, using the ROG animation");
        }
        self.try_idle(cooler, Screen::Rog)?;
        Ok(())
    }

    fn check<T: Transport>(
        &mut self,
        cooler: &mut Cooler<T>,
        sensors: bool,
        now: Instant,
    ) -> Result<()> {
        let expected = match self.shown {
            Shown::Unknown => return Ok(()),
            Shown::Idle(screen) => screen,
            Shown::Sensors(_) => Screen::Sensors,
        };
        let was_sensors = expected == Screen::Sensors;
        // Check on both transitions too: heat can arrive before the next check, and Apply
        // puts a new screen on the panel just before switching from Always to When hot.
        if was_sensors == sensors && now.duration_since(self.checked) < CHECK_EVERY {
            return Ok(());
        }
        self.checked = now;
        let actual = cooler.screen()?;
        if actual != expected {
            // An idle choice is the user's to make. Only replace stale readings while cool,
            // or take the panel back for readings that should still be showing.
            if actual == Screen::Sensors || was_sensors && sensors {
                self.shown = Shown::Unknown;
            } else {
                self.adopted = Some(actual);
                self.shown = Shown::Idle(actual);
            }
        } else if !sensors
            && actual == Screen::Rog
            && self.adopted.is_none()
            && let Some(slot) = self.idle_gif
            && cooler.is_playable(Media::Gif, slot)?
        {
            // The idle GIF may have been stored again since it was found missing.
            self.shown = Shown::Unknown;
        }
        Ok(())
    }

    /// Sends only what changed.
    fn draw<T: Transport>(
        &mut self,
        cooler: &mut Cooler<T>,
        page: Option<Vec<Line>>,
        now: Instant,
    ) -> Result<()> {
        self.check(cooler, page.is_some(), now)?;
        match (page, &mut self.shown) {
            (None, Shown::Idle(_)) => {}
            (None, _) => self.idle(cooler)?,
            (Some(page), Shown::Sensors(old)) if old.len() == page.len() => {
                for (i, line) in page.into_iter().enumerate() {
                    if old[i] != line {
                        cooler.update_sensor(i, &line)?;
                        old[i] = line;
                    }
                }
            }
            (Some(page), _) => {
                cooler.show_sensors(&page)?;
                self.shown = Shown::Sensors(page);
            }
        }
        Ok(())
    }
}

/// Notices when the configuration file changes, so an edit applies at the next round without a
/// restart. The desktop app replaces the file atomically; an editor that writes it in place may
/// be read half-written, which fails to parse and is read again at its next change.
struct Watch {
    path: PathBuf,
    stamp: Option<(Option<SystemTime>, u64)>,
    /// `ryujin run --mode` wins over the file, before and after a reload.
    mode: Option<Mode>,
}

impl Watch {
    fn new(path: PathBuf, mode: Option<Mode>) -> Self {
        let stamp = Self::stamp(&path);
        Self { path, stamp, mode }
    }

    fn stamp(path: &PathBuf) -> Option<(Option<SystemTime>, u64)> {
        fs::metadata(path)
            .ok()
            .map(|m| (m.modified().ok(), m.len()))
    }

    fn load(&self) -> Result<Config> {
        let mut config = Config::load_from(&self.path)?;
        config.mode = self.mode.unwrap_or(config.mode);
        Ok(config)
    }

    /// The new configuration once the file changed (created, edited or removed).
    fn changed(&mut self) -> Option<Result<Config>> {
        let stamp = Self::stamp(&self.path);
        if stamp == self.stamp {
            return None;
        }
        self.stamp = stamp;
        Some(self.load())
    }
}

struct Daemon {
    config: Config,
    sensors: Sensors,
    thermostat: Thermostat,
    display: Display,
}

impl Daemon {
    /// Applies a new configuration without losing what is on the panel or the thermostat's state.
    fn reload(&mut self, config: Config) {
        let idle_changed = config.idle_gif != self.config.idle_gif;
        if idle_changed {
            self.display.adopted = None;
        }
        let redraw = match &self.display.shown {
            Shown::Sensors(_) => config.lines != self.config.lines,
            Shown::Idle(_) => idle_changed,
            Shown::Unknown => false,
        };
        if redraw {
            self.display.shown = Shown::Unknown;
        }
        self.display.idle_gif = config.idle_gif;
        self.thermostat.limits = config.hot.clone();
        self.config = config;
    }

    fn tick<T: Transport>(&mut self, cooler: &mut Cooler<T>) -> Result<()> {
        let coolant = cooler.coolant()?;
        let now = Instant::now();
        // Every round, shown or not: the load is an average since the previous sample.
        self.sensors.sample();
        let show_page = match self.config.mode {
            Mode::Sensors => true,
            Mode::Auto => {
                let cpu = self
                    .sensors
                    .read(&Sensor::Cpu, &coolant)
                    .and_then(Reading::celsius);
                self.thermostat.update(cpu, Some(coolant.temperature), now)
            }
        };
        let page = show_page.then(|| {
            let line = |l: &LineConfig| Line {
                label: l.label.clone(),
                value: l
                    .sensor
                    .iter()
                    .map(|s| {
                        let reading = self.sensors.read(s, &coolant);
                        reading.map_or_else(|| "--".into(), Reading::for_panel)
                    })
                    .collect::<Vec<_>>()
                    .join(" "),
            };
            self.config.lines.iter().map(line).collect()
        });
        self.display.draw(cooler, page, now)
    }

    /// One round, skipped while another command has the cooler.
    fn step(&mut self, connection: &mut Option<Cooler<Usb>>) -> Result<()> {
        let cooler = match connection {
            Some(c) => c,
            none => none.insert(Cooler::open()?),
        };
        if !cooler.io().try_lock()? {
            self.thermostat.interrupt();
            return Ok(());
        }
        let result = self.tick(cooler);
        cooler.io().unlock()?;
        result
    }

    /// The panel would keep the last values forever, so leave it on the idle screen.
    fn leave(&mut self, connection: Option<Cooler<Usb>>) -> Result<()> {
        if matches!(self.display.shown, Shown::Idle(_)) {
            return Ok(());
        }
        let mut cooler = match connection {
            Some(c) => c,
            None => Cooler::open()?,
        };
        for _ in 0..20 {
            if cooler.io().try_lock()? {
                return self.display.idle(&mut cooler);
            }
            sleep(Duration::from_millis(100));
        }
        anyhow::bail!("another command is using the cooler")
    }
}

/// Runs until `stop` gets a message, with the configuration file read again whenever it changes.
/// Unplugging and suspend are retried.
pub fn run(mode: Option<Mode>, stop: &Receiver<()>) -> Result<()> {
    let _only_one = lock::daemon()?;
    let mut watch = Watch::new(Config::path()?, mode);
    let config = watch.load()?;
    let mut daemon = Daemon {
        sensors: Sensors::default(),
        thermostat: Thermostat::new(config.hot.clone()),
        display: Display::new(config.idle_gif),
        config,
    };
    let mut connection = None;
    let mut last_error = String::new();
    loop {
        match watch.changed() {
            None => {}
            Some(Ok(config)) => {
                eprintln!("{} changed, using it", watch.path.display());
                daemon.reload(config);
            }
            Some(Err(e)) => eprintln!("{e:#}; keeping the previous settings"),
        }
        let interval = Duration::from_secs(daemon.config.interval);
        let wait = match daemon.step(&mut connection) {
            Ok(()) => {
                if !last_error.is_empty() {
                    eprintln!("the cooler is back");
                    last_error.clear();
                }
                interval
            }
            Err(e) => {
                let text = format!("{e:#}");
                if text != last_error {
                    eprintln!("{text}; retrying every {} s", RETRY_AFTER.as_secs());
                    last_error = text;
                }
                connection = None;
                daemon.display.shown = Shown::Unknown;
                daemon.thermostat.interrupt();
                daemon.sensors.forget_samples();
                RETRY_AFTER
            }
        };
        match stop.recv_timeout(wait) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    if let Err(e) = daemon.leave(connection) {
        eprintln!("could not restore the idle screen: {e:#}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cooler::Upload;
    use crate::cooler::fake::Fake;

    fn thermostat() -> (Thermostat, Instant) {
        (
            Thermostat::new(Hot {
                cpu: 75.0,
                water: 45.0,
                margin: 5.0,
                hold: 10,
            }),
            Instant::now(),
        )
    }

    #[test]
    fn a_short_spike_does_not_change_the_screen() {
        let (mut t, start) = thermostat();
        let at = |s| start + Duration::from_secs(s);
        assert!(!t.update(Some(90.0), Some(35.0), at(0)));
        assert!(!t.update(Some(90.0), Some(35.0), at(8)));
        assert!(!t.update(Some(50.0), Some(35.0), at(9)));
        assert!(
            !t.update(Some(90.0), Some(35.0), at(12)),
            "the count starts over"
        );
        assert!(t.update(Some(90.0), Some(35.0), at(22)));
    }

    #[test]
    fn cools_only_below_the_margin() {
        let (mut t, start) = thermostat();
        let at = |s| start + Duration::from_secs(s);
        t.update(None, Some(46.0), at(0));
        assert!(t.update(None, Some(46.0), at(10)), "water alone is enough");
        assert!(t.update(Some(72.0), Some(35.0), at(20)));
        assert!(
            t.update(Some(72.0), Some(35.0), at(60)),
            "72 is inside the margin"
        );
        assert!(t.update(Some(60.0), Some(35.0), at(61)));
        assert!(!t.update(Some(60.0), Some(35.0), at(71)));
    }

    #[test]
    fn a_lost_cpu_sensor_does_not_count_as_cool() {
        let (mut t, start) = thermostat();
        let at = |s| start + Duration::from_secs(s);
        t.update(Some(90.0), Some(35.0), at(0));
        assert!(t.update(Some(90.0), Some(35.0), at(10)));
        assert!(t.update(None, Some(35.0), at(20)));
        assert!(t.update(None, Some(35.0), at(90)));
        t.update(Some(50.0), Some(35.0), at(91));
        assert!(!t.update(Some(50.0), Some(35.0), at(101)));
    }

    #[test]
    fn one_hot_reading_before_the_sensor_is_lost_is_not_heat() {
        let (mut t, start) = thermostat();
        let at = |s| start + Duration::from_secs(s);
        t.update(Some(90.0), Some(35.0), at(0));
        assert!(!t.update(None, Some(35.0), at(10)));
        assert!(!t.update(None, Some(35.0), at(30)));
    }

    #[test]
    fn time_without_readings_does_not_count() {
        let (mut t, start) = thermostat();
        let at = |s| start + Duration::from_secs(s);
        t.update(Some(90.0), Some(35.0), at(0));
        t.interrupt();
        assert!(!t.update(Some(90.0), Some(35.0), at(20)));
        assert!(t.update(Some(90.0), Some(35.0), at(30)));
    }

    fn page(value: &str) -> Option<Vec<Line>> {
        Some(vec![Line {
            label: "CPU".into(),
            value: value.into(),
        }])
    }

    #[test]
    fn notices_edits_to_the_configuration_file() {
        let dir = std::env::temp_dir().join(format!("ryujin-watch-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let _ = fs::remove_file(&path);
        let mut watch = Watch::new(path.clone(), None);
        assert!(watch.changed().is_none(), "no file and no change");
        assert_eq!(watch.load().unwrap(), Config::default());

        fs::write(&path, "interval = 7").unwrap();
        assert_eq!(watch.changed().unwrap().unwrap().interval, 7);
        assert!(watch.changed().is_none(), "read once per change");

        fs::write(&path, "interval = 700").unwrap();
        assert!(watch.changed().unwrap().is_err(), "a bad file is reported");
        fs::write(&path, "mode = \"auto\"\ninterval = 3").unwrap();
        let mut forced = Watch::new(path.clone(), Some(Mode::Sensors));
        assert_eq!(forced.load().unwrap().mode, Mode::Sensors, "--mode wins");
        assert!(forced.changed().is_none());
        assert_eq!(watch.changed().unwrap().unwrap().interval, 3);

        fs::remove_file(&path).unwrap();
        assert_eq!(watch.changed().unwrap().unwrap(), Config::default());
        let _ = fs::remove_dir(&dir);
    }

    #[test]
    fn a_reload_redraws_only_what_it_changes() {
        let mut c = Cooler::new(Fake {
            gif: 1 << 3,
            ..Fake::default()
        });
        let mut daemon = Daemon {
            config: Config::default(),
            sensors: Sensors::default(),
            thermostat: Thermostat::new(Hot::default()),
            display: Display::new(None),
        };
        let now = Instant::now();
        daemon.display.draw(&mut c, page("48"), now).unwrap();

        let mut same_lines = Config::default();
        same_lines.hot.cpu = 60.0;
        daemon.reload(same_lines);
        assert!(matches!(daemon.display.shown, Shown::Sensors(_)));
        assert_eq!(daemon.thermostat.limits.cpu, 60.0);

        let mut other_lines = Config::default();
        other_lines.lines.pop();
        daemon.reload(other_lines);
        assert_eq!(
            daemon.display.shown,
            Shown::Unknown,
            "the page is drawn again"
        );

        daemon.display.draw(&mut c, None, now).unwrap();
        c.show_clock(true).unwrap();
        let check = now + CHECK_EVERY;
        daemon.display.draw(&mut c, None, check).unwrap();
        assert_eq!(daemon.display.shown, Shown::Idle(Screen::Clock));
        let mut idle_gif = daemon.config.clone();
        idle_gif.idle_gif = Some(3);
        daemon.reload(idle_gif);
        assert_eq!(
            daemon.display.shown,
            Shown::Unknown,
            "the idle screen is picked again"
        );
        assert_eq!(daemon.display.idle_gif, Some(3));
        daemon.display.draw(&mut c, None, check).unwrap();
        assert_eq!(c.screen().unwrap(), Screen::Gif(3));
    }

    #[test]
    fn draws_once_then_updates_only_what_changed() {
        let mut c = Cooler::new(Fake::default());
        let mut d = Display::new(None);
        let now = Instant::now();
        d.draw(&mut c, page("48"), now).unwrap();
        let after_page = c.io().commands.len();
        d.draw(&mut c, page("48"), now).unwrap();
        assert_eq!(
            c.io().commands.len(),
            after_page,
            "nothing changed, nothing sent"
        );
        d.draw(&mut c, page("49"), now).unwrap();
        assert_eq!(c.io().commands.len(), after_page + 1);
        d.draw(&mut c, None, now).unwrap();
        assert_eq!(d.shown, Shown::Idle(Screen::Rog));
    }

    #[test]
    fn keeps_the_clock_while_idle_and_restores_it_after_heat() {
        let mut c = Cooler::new(Fake {
            gif: 0b10,
            ..Fake::default()
        });
        let mut d = Display::new(Some(1));
        let now = Instant::now();
        d.draw(&mut c, None, now).unwrap();
        c.show_clock(false).unwrap();
        let before = c.io().commands.len();
        d.draw(&mut c, None, now + Duration::from_secs(5)).unwrap();
        assert_eq!(c.io().commands.len(), before);
        let check = now + CHECK_EVERY;
        d.draw(&mut c, None, check).unwrap();
        assert_eq!(c.io().commands.len(), before + 1, "only read the screen");
        assert_eq!(c.screen().unwrap(), Screen::Clock);
        d.draw(&mut c, page("90"), check).unwrap();
        assert_eq!(c.screen().unwrap(), Screen::Sensors);
        d.draw(&mut c, None, check).unwrap();
        assert_eq!(c.screen().unwrap(), Screen::Clock);
    }

    #[test]
    fn switching_pages_catches_choices_between_checks() {
        let mut c = Cooler::new(Fake {
            gif: 1,
            ..Fake::default()
        });
        let mut d = Display::new(None);
        let now = Instant::now();
        d.draw(&mut c, page("48"), now).unwrap();
        // Display applies the clock, then changes Always to When hot.
        c.show_clock(true).unwrap();
        d.draw(&mut c, None, now).unwrap();
        assert_eq!(c.screen().unwrap(), Screen::Clock);
        // A GIF replaces it just before the machine heats up.
        c.show(Media::Gif, 0).unwrap();
        d.draw(&mut c, page("90"), now).unwrap();
        d.draw(&mut c, None, now).unwrap();
        assert_eq!(c.screen().unwrap(), Screen::Gif(0));
    }

    #[test]
    fn an_adopted_gif_deleted_while_hot_falls_back_to_the_configured_gif() {
        let mut c = Cooler::new(Fake {
            gif: 0b110,
            ..Fake::default()
        });
        let mut d = Display::new(Some(1));
        let now = Instant::now();
        d.draw(&mut c, None, now).unwrap();
        c.show(Media::Gif, 2).unwrap();
        let check = now + CHECK_EVERY;
        d.draw(&mut c, None, check).unwrap();
        assert_eq!(c.screen().unwrap(), Screen::Gif(2));
        d.draw(&mut c, page("90"), check).unwrap();
        c.delete(Media::Gif, 2).unwrap();
        d.draw(&mut c, None, check).unwrap();
        assert_eq!(c.screen().unwrap(), Screen::Gif(1));
    }

    #[test]
    fn a_picture_stays_until_heat_but_has_no_slot_to_restore() {
        let mut c = Cooler::new(Fake {
            jpg: 1,
            ..Fake::default()
        });
        let mut d = Display::new(None);
        let now = Instant::now();
        d.draw(&mut c, None, now).unwrap();
        c.show(Media::Jpg, 0).unwrap();
        let check = now + CHECK_EVERY;
        d.draw(&mut c, None, check).unwrap();
        assert_eq!(c.screen().unwrap(), Screen::Picture);
        d.draw(&mut c, page("90"), check).unwrap();
        d.draw(&mut c, None, check).unwrap();
        assert_eq!(c.screen().unwrap(), Screen::Rog);
    }

    #[test]
    fn a_chosen_rog_animation_is_not_a_missing_gif_fallback() {
        let mut c = Cooler::new(Fake {
            gif: 1,
            ..Fake::default()
        });
        let mut d = Display::new(Some(0));
        let now = Instant::now();
        d.draw(&mut c, None, now).unwrap();
        c.show_rog().unwrap();
        d.draw(&mut c, None, now + CHECK_EVERY).unwrap();
        d.draw(&mut c, None, now + CHECK_EVERY * 2).unwrap();
        assert_eq!(c.screen().unwrap(), Screen::Rog);
        c.show_sensors(&page("stale").unwrap()).unwrap();
        d.draw(&mut c, None, now + CHECK_EVERY * 3).unwrap();
        assert_eq!(c.screen().unwrap(), Screen::Rog);
    }

    #[test]
    fn takes_the_sensor_page_back_at_the_next_check_while_hot() {
        let mut c = Cooler::new(Fake::default());
        let mut d = Display::new(None);
        let now = Instant::now();
        d.draw(&mut c, page("90"), now).unwrap();
        c.show_clock(true).unwrap();
        let check = now + CHECK_EVERY;
        d.draw(&mut c, page("90"), check).unwrap();
        assert_eq!(c.screen().unwrap(), Screen::Sensors);
        d.draw(&mut c, None, check).unwrap();
        assert_eq!(c.screen().unwrap(), Screen::Rog, "no adoption while hot");
    }

    #[test]
    fn a_deleted_idle_gif_falls_back_to_the_rog_animation() {
        let mut c = Cooler::new(Fake::default());
        let mut d = Display::new(Some(4));
        let now = Instant::now();
        d.draw(&mut c, page("90"), now).unwrap();
        d.draw(&mut c, None, now).unwrap();
        assert_eq!(
            (c.screen().unwrap(), &d.shown),
            (Screen::Rog, &Shown::Idle(Screen::Rog))
        );
        d.draw(&mut c, None, now + Duration::from_secs(40)).unwrap();
        assert_eq!(
            d.shown,
            Shown::Idle(Screen::Rog),
            "the fallback is the expected screen"
        );
        let mut c = Cooler::new(Fake {
            gif: 1 << 4,
            ..Fake::default()
        });
        c.show_rog().unwrap();
        d.draw(&mut c, None, now + Duration::from_secs(80)).unwrap();
        assert_eq!(
            c.screen().unwrap(),
            Screen::Gif(4),
            "it is used again once it is stored"
        );
    }

    #[test]
    fn never_plays_the_idle_gif_after_its_upload_failed() {
        let mut c = Cooler::new(Fake {
            gif: 0b1111,
            fail_after_chunks: Some(1),
            lose_end_events: 1,
            ..Fake::default()
        });
        let mut d = Display::new(Some(4));
        let now = Instant::now();
        d.draw(&mut c, None, now).unwrap();
        let file = Upload {
            media: Media::Gif,
            slot: 4,
            data: &[7; 9000],
            replace: false,
            show: false,
        };
        assert!(c.upload(&file, |_| true).is_err());
        assert!(c.storage().unwrap().is_used(Media::Gif, 4));
        // At the periodic check, and again when a hot spell ends.
        d.draw(&mut c, None, now + Duration::from_secs(40)).unwrap();
        assert_eq!(c.screen().unwrap(), Screen::Rog);
        d.draw(&mut c, page("90"), now + Duration::from_secs(41))
            .unwrap();
        d.draw(&mut c, None, now + Duration::from_secs(42)).unwrap();
        assert_eq!(c.screen().unwrap(), Screen::Rog);
    }
}
