<div align="center">

<img src="docs/images/ryujin-header.svg" width="100%" alt="ryujin-lcd: the Ryujin III LCD, driven from Linux, without Armoury Crate. A drawing of the 320x240 panel showing the sensor page: CPU 62 °C, Water 33 °C, Pump 2400 RPM.">

<p>
  <a href="#requirements"><img alt="Linux" src="https://img.shields.io/badge/platform-Linux-D3121E?style=flat-square&labelColor=121214&logo=linux&logoColor=white"></a>
  <a href="#for-maintainers"><img alt="Rust 1.91 or newer" src="https://img.shields.io/badge/rust-1.91%2B-F74C00?style=flat-square&labelColor=121214&logo=rust&logoColor=white"></a>
  <a href="#requirements"><img alt="ROG Ryujin III 360, USB 0b05:1aa2" src="https://img.shields.io/badge/cooler-Ryujin_III_360-2C2C31?style=flat-square&labelColor=121214"></a>
  <a href="docs/protocol.md"><img alt="Firmware AURJ2-S750-0108" src="https://img.shields.io/badge/firmware-0108-2C2C31?style=flat-square&labelColor=121214"></a>
  <a href="#what-it-avoids-on-purpose"><img alt="No pump or fan control" src="https://img.shields.io/badge/pump_%26_fan-untouched-4ADE80?style=flat-square&labelColor=121214"></a>
  <a href="LICENSE"><img alt="MIT" src="https://img.shields.io/badge/license-MIT-49494F?style=flat-square&labelColor=121214"></a>
  <a href="https://github.com/zaclanzon/ryujin-iii-lcd-linux"><img alt="Protocol decoded by ryujin-iii-lcd-linux" src="https://img.shields.io/badge/protocol-ryujin--iii--lcd--linux-5865F2?style=flat-square&labelColor=121214&logo=github&logoColor=white"></a>
</p>

**CLI and optional [desktop app](#desktop-app), no Python** · 📡 **[Protocol](docs/protocol.md)** · ⚙️ **[Default configuration](contrib/config.toml)** ·
🤖 **[Agent notes](AGENTS.md)**

> ryujin-lcd puts your own GIFs and pictures, the clock, the ROG animation and live sensors on the LCD of the
> ASUS ROG Ryujin III, from Linux and without Armoury Crate. It stores files in the cooler, picks what to show, and
> switches to the sensors while the machine is hot.

</div>

> [!IMPORTANT]
> **It never sets the pump or fan speed.** The first speed command over USB takes the pump off the motherboard header
> and runs it at maximum until it is set again ([liquidctl#923](https://github.com/liquidctl/liquidctl/issues/923)).
> Cooling stays with your motherboard; this program only drives the screen.

> [!CAUTION]
> **Keep liquidctl, OpenRGB and other programs off the cooler during an upload.** They do not use this program's
> lock, and an interrupted write can leave a partial file in the slot ([how that is handled](#uploads-that-clean-up)).

## Contents

- [Overview](#overview)
- [Quick start](#quick-start)
- [Desktop app](#desktop-app)
- [Commands](#commands)
- [How it works](#how-it-works)
- [Configuration](#configuration)
- [What it avoids on purpose](#what-it-avoids-on-purpose)
- [Requirements](#requirements)
- [For maintainers](#for-maintainers)
- [Credits](#credits)
- [License](#license)

## Overview

<table>
<tr>
<td width="33%" valign="top">

### 🖼️ Your GIFs and pictures

GIF, PNG, JPEG, WebP or BMP in, 320x240 out: cropped to 4:3 from the centre, transparency on black. GIFs **stay
animated**; everything else becomes a JPEG. The first empty slot is used and shown.

</td>
<td width="33%" valign="top">

### 🌡️ Live sensors

Up to three lines of CPU, GPU and water temperature, CPU and GPU load, RAM, pump and fan RPM, or any hwmon
`temp`/`fan` input. Values change **in place**, without the flicker of a redrawn page.

</td>
<td width="33%" valign="top">

### 🔥 Shows up when it's hot

In `auto` mode, `ryujin run` keeps your choice on screen and switches to the sensors while the CPU or the water
is over its limit, with a hold time and a margin so a short spike does not flip it.

</td>
</tr>
<tr>
<td valign="top">

### 🧯 Uploads that clean up

A failed or cancelled upload is closed and its partial file removed when the cooler confirms both steps. Slots left
unverified are recorded, and nothing plays them by itself.

</td>
<td valign="top">

### 🤝 Shares the cooler

Commands take a lock on the device; `ryujin run` skips its rounds meanwhile. Unplugging and suspend are retried
every few seconds.

</td>
<td valign="top">

### 🛡️ Careful by design

No pump or fan speed, no raw commands, no selecting an empty slot (it can reset the panel), no overwriting a used
slot without `--force`.

</td>
</tr>
</table>

| | |
|---|---|
| **Binary** | `ryujin`, one Rust program; `cargo install --path . --root ~/.local` |
| **Talks to** | The cooler's HID node for every command; its USB bulk endpoint for file data, during uploads only |
| **Access** | The udev rule in [`contrib/60-ryujin.rules`](contrib/60-ryujin.rules), or the one the `liquidctl` package ships |
| **Storage** | 16 GIF slots and 16 picture slots; `ryujin status` shows what is used and how many KB are free |
| **Configuration** | `~/.config/ryujin/config.toml`, every key optional; `ryujin config` prints the default |
| **With the session** | The systemd user unit in [`contrib/ryujin.service`](contrib/ryujin.service) runs `ryujin run` |
| **Unfinished uploads** | Listed in `~/.local/state/ryujin/pending` until verified |

## Quick start

1. Install the binary into `~/.local/bin`:

   ```sh
   cargo install --path . --root ~/.local
   ```

2. Give your login access to the cooler. The `liquidctl` package already ships a rule; without it:

   ```sh
   sudo install -m644 contrib/60-ryujin.rules /etc/udev/rules.d/
   sudo udevadm control --reload && sudo udevadm trigger
   ```

3. Check that it sees the cooler, then put something on the screen:

   ```sh
   ryujin status
   ryujin upload cat.gif
   ```

4. To keep the sensors and the idle screen going with your session:

   ```sh
   install -Dm644 contrib/ryujin.service ~/.config/systemd/user/ryujin.service
   systemctl --user enable --now ryujin
   ```

## Desktop app

<p align="center">
  <img src="docs/images/app-files.png" width="100%" alt="The Display page of ryujin-app: a drawing of the panel previewing GIF slot 4 on the left with brightness, coolant 36.3 °C and pump speeds below it; on the right the Animation, Your files, Clock and Sensors modes, a grid of 16 GIF slots with thumbnails and their state, and a footer saying Show GIF slot 4 with Revert and Apply.">
</p>

<table>
<tr>
<td width="50%"><img src="docs/images/app-clock.png" alt="Clock mode: 24-hour and 12-hour tiles drawn as small panels, the 12-hour one selected and previewed on the panel drawing, ready to apply."></td>
<td width="50%"><img src="docs/images/app-sensors.png" alt="Sensor page: the panel drawing previews CPU, GPU and RAM lines; the form sets when to show the page, the idle screen, three sensor lines with presets, and the temperature limits."></td>
</tr>
<tr>
<td align="center"><sub>Clock: pick a format, see it on the panel drawing, then apply</sub></td>
<td align="center"><sub>Sensor page: the lines <code>ryujin run</code> shows, with a live preview</sub></td>
</tr>
</table>

For a window instead of the command line, follow steps 1 and 2 of [Quick start](#quick-start).
The app looks for `ryujin` beside it or on `PATH` for sensor updates. With Rust 1.95 or newer and
OpenGL on Wayland or X11:

```sh
cargo install --path app --root ~/.local
install -Dm644 contrib/ryujin-app.svg ~/.local/share/icons/hicolor/scalable/apps/ryujin-app.svg
desktop-file-install --dir ~/.local/share/applications \
  --set-key=Exec --set-value="$HOME/.local/bin/ryujin-app" contrib/ryujin-app.desktop
```

It then shows up in the application launcher as **Ryujin LCD**. For an icon in the panel's tray
(StatusNotifier, such as Waybar's) that shows the coolant temperature and opens the window, start
`ryujin-app --tray` with the session:

```sh
install -Dm644 contrib/ryujin-tray.service ~/.config/systemd/user/ryujin-tray.service
systemctl --user enable --now ryujin-tray.service
```

The tray only reads the cooler, every ten seconds, and skips a reading while another program uses
it. The app refreshes every ten seconds
and draws the panel as the cooler reports it. The cooler cannot send its files back, so `ryujin` keeps
a copy of each file it stores in `~/.local/state/ryujin/copies`, and the app shows those as slot
thumbnails and plays the GIF on screen. For a slot filled before that, or by Armoury Crate, pick its
original file under **Your files**: nothing is sent to the cooler.

The window has two pages. **Display** keeps a drawing of the panel on the left and what it can show on
the right: the ROG animation, your files, the clock (24- or 12-hour) or the sensor page. Picking one
previews it on the drawing; **Apply** (Ctrl+Enter) puts it on the panel and **Revert** (Esc) drops it.
A file dropped on the window, or chosen with **Upload file…** (Ctrl+O), is converted and previewed
first; it is stored only when you apply, in the first free slot or the one you pick. Brightness applies
as soon as you let go of the slider. Closing the window during an upload cancels it and waits for the
cleanup.

Choose **Sensors** and press **Apply** to keep the readings on screen, even after you close the
window. This sets **Show** to **Always** and starts updates if they are off, now and with each
session. Apply the animation, a file or the clock and **Show** goes back to **When hot** once the
new screen is up. **Store only** leaves it alone.

**Sensor page** edits the CLI configuration and previews the saved layout. For each line,
pick a preset from the arrow next to **Sensors** or type an expression such as `cpu+cpu_load` or
`driver/temp1`. Changes save by themselves and `ryujin run` picks them up within a few seconds;
**Edit TOML** keeps the file's comments and waits for **Save**. **Turn off** stops updates and
keeps them from starting with the session. **Turn on** starts them again. Like applying **Sensors**,
it installs the systemd user unit if missing and enables it.
Ctrl+1 and Ctrl+2 switch pages, F5 reads the cooler again.

## Commands

```sh
ryujin status                 # coolant, pump, what is on screen, what is stored
ryujin show gif 4             # a stored file
ryujin rog                    # the built-in animation
ryujin clock                  # --h12 for a 12-hour clock
ryujin upload cat.gif         # converts to 320x240, uses the first empty slot, shows it
ryujin upload photo.png --slot 2 --force
ryujin upload logo.png --no-show
ryujin delete gif 9
ryujin brightness 60
ryujin run                    # idle screen, sensors while the machine is hot
ryujin run --mode sensors     # always the sensors
ryujin config                 # default configuration and where to save it
```

`ryujin <command> --help` explains each one. When `ryujin run` is active, a one-off command still works:
it waits for the lock and leaves the configuration alone.

### `ryujin run`

In `auto` mode the panel starts on the configured idle GIF or the ROG animation. While the machine
is cool, put something else on the panel from the app or the command line and it stays there.
When the machine gets hot, the readings take over. Once it cools down, the animation, GIF or clock
comes back. The cooler does not report the clock format or which picture it shows, so a clock
comes back in 24-hour format and a picture gives way to the configured idle screen. A deleted or
incomplete GIF also falls back to that screen. Changing `idle_gif` or restarting `ryujin run`
resets the choice.

In `sensors` mode the readings stay up even while cool. While readings are due, `ryujin run` puts
them back at the next panel check if another command changed the screen. It checks on the first
round at least 30 seconds after the last check and when switching to or from the readings.
`--mode` overrides the [configuration](#configuration) until `ryujin run` stops.

### Uploads that clean up

A failed or cancelled upload (Ctrl-C included) is closed and its partial file removed when the cooler confirms both
steps, and the error says what is left in the slot. When it does not, or after a crash or power loss in the middle of
an upload, the slot may hold a partial file. The slot being written is noted in `~/.local/state/ryujin/pending` until
the upload is verified, and neither `show` nor `ryujin run` plays a slot listed there. Upload the file again, delete
it, or check it with `ryujin show gif 4 --force`.

`ryujin run` may stay active during all this. Only one runs per user.

## How it works

The cooler is a composite USB device: commands and their replies go through its HID interface, file data through a
vendor bulk interface. `ryujin` finds it through sysfs, so no kernel module beyond the standard ones is involved.

```mermaid
flowchart LR
  cmd(["ryujin status · show · upload …"]) --> lock{{"lock on the HID node"}}
  run(["ryujin run"]) -->|"each round, if free"| lock
  sensors["hwmon · /proc · NVML"] --> run
  lock --> cooler["Cooler<br/>commands, events, read-back"]
  cooler -->|"EC commands · EE events"| hid["hidraw<br/>HID interface"]
  cooler -->|"file data, uploads only"| bulk["USB bulk OUT 0x01<br/>vendor interface"]
  hid --> fw[("Ryujin III firmware<br/>320x240 LCD")]
  bulk --> fw
  cooler -.-> pending[("pending uploads<br/>~/.local/state/ryujin")]

  classDef step fill:#1A1A1D,stroke:#2C2C31,color:#F2F2F2
  classDef edge fill:#121214,stroke:#F51928,color:#FF8A91
  classDef data fill:#242428,stroke:#7A7A80,color:#F2F2F2
  classDef gate fill:#D3121E,stroke:#8B0000,color:#fff
  class cooler,hid,bulk,sensors step
  class cmd,run edge
  class fw,pending data
  class lock gate
```

- **Every screen change is read back.** The cooler acknowledges a command before the panel switches, so `ryujin`
  asks the panel what it shows until it matches.
- **Events, not replies, confirm storage work.** On firmware 0108 the cooler loses replies and events now and then;
  a write counts as started, finished or removed only when its event arrives.
- **Files are padded to 4096 bytes.** The cooler loses the acknowledgement of a short last block, so the padding is
  announced as part of the file; GIF and JPEG decoders ignore what follows the picture.
- **The GIF pauses during storage work.** While a GIF plays, storage replies get lost, so uploads and deletes show a
  short "Storage busy" page and bring the animation back afterwards.

The full wire protocol, with what was captured and what was measured here, is in [`docs/protocol.md`](docs/protocol.md).

## Configuration

`ryujin run` reads `~/.config/ryujin/config.toml` (or `$XDG_CONFIG_HOME/ryujin/config.toml`) and reads it again
whenever it changes, so edits apply without a restart; a file that does not parse is reported and the previous
settings stay. Every key is optional;
`ryujin config` prints this default and where to save it:

```toml
mode = "auto"        # "auto": idle screen, sensors while hot · "sensors": always the sensors
interval = 2         # seconds between readings, 1 to 60
# idle_gif = 0       # stored GIF for the idle screen; the ROG animation without it

# One to three lines. Sensors: cpu, gpu, water, cpu_load, gpu_load, ram, pump, fan, or a hwmon
# input such as "nct6798/fan2". Join up to four with "+": "cpu+cpu_load".
lines = [
    { label = "CPU", sensor = "cpu" },
    { label = "Water", sensor = "water" },
    { label = "Pump", sensor = "pump" },
]

[hot]                # either limit for `hold` seconds is hot; `margin` below both for `hold` more is cool
cpu = 75.0
water = 45.0
margin = 5.0
hold = 10
```

Labels are plain ASCII, up to 18 characters: the panel's font has no accents there.

## What it avoids on purpose

- **Pump and fan speed.** The first speed command over USB takes the pump off the motherboard header and runs it at
  maximum until it is set again ([liquidctl#923](https://github.com/liquidctl/liquidctl/issues/923)).
- **Raw commands.** Unknown ids may reach the firmware's format or chip-write functions.
- **Empty slots.** Selecting one can reset the panel, so `show` checks first.
- **Overwriting.** A used slot needs `--force`.

## Requirements

- **Linux** with the cooler's USB cable connected to the motherboard.
- **ASUS ROG Ryujin III 360** (`0b05:1aa2`, firmware `AURJ2-S750-0108`): tested. The **White** (`1ada`) and **EVA**
  (`1ade`) editions are accepted and untested here. The **Extreme** is not supported: its panel and endpoints are
  different.
- **Rust 1.91** or newer to build it.
- Access to the cooler: the udev rule above (or liquidctl's) gives it to whoever is logged in at the machine.
- Optional: the **NVIDIA driver** for the `gpu` and `gpu_load` sensors. Without it those lines show `--`.

## For maintainers

```sh
cargo test --workspace          # simulated cooler; no hardware or display needed
cargo clippy --workspace --all-targets
cargo fmt --all --check
```

Every subcommand except `ryujin config` talks to the real cooler, and `upload` and `delete` change what it stores:
the tests are the way to check a change. Start with [`AGENTS.md`](AGENTS.md) for the architecture and the rules, and
[`docs/protocol.md`](docs/protocol.md) for the protocol; its last section was measured with this project and
corrects the text above it.

<details>
<summary><b>Repository layout</b></summary>

| Path | What it is |
|:--|:--|
| `src/transport.rs` | Finding the cooler; the HID and USB bulk pipes |
| `src/lib.rs`, `src/main.rs`, `app/` | Shared library, CLI and optional desktop app |
| `src/protocol.rs` | Bytes in and out, no I/O |
| `src/cooler.rs` | Every command, the upload and its cleanup, and the simulated cooler the tests use |
| `src/daemon.rs` | `ryujin run`: the thermostat and what is on screen |
| `src/sensors.rs`, `src/media.rs`, `src/config.rs` | Readings, image conversion, the configuration file |
| `src/pending.rs`, `src/lock.rs` | Unfinished uploads; one `ryujin run` per user |
| `contrib/` | The udev rule, the systemd user unit and the default configuration |
| `docs/` | The protocol, the README's images and the app screenshots |

</details>

## Credits

The protocol was decoded by Zac Lanzon in
[ryujin-iii-lcd-linux](https://github.com/zaclanzon/ryujin-iii-lcd-linux) (MIT), and
[`docs/protocol.md`](docs/protocol.md) is a copy of that write-up. This program is a rewrite based on that work.
The warning about pump speed comes from [liquidctl#923](https://github.com/liquidctl/liquidctl/issues/923).

## License

MIT: see [`LICENSE`](LICENSE).

ASUS, ROG, Ryujin and Armoury Crate are trademarks of ASUSTeK Computer Inc. ryujin-lcd is an independent project, not
affiliated with, endorsed by or supported by ASUS. Other names belong to their owners.

<div align="center">
<img src="docs/images/ryujin-footer.svg" width="100%" alt="">
</div>
