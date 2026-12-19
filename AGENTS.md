# AGENTS.md

## Project overview

`ryujin` (CLI) and `ryujin-app` (desktop) share `ryujin-lcd` to drive the 320x240 LCD of the ASUS ROG Ryujin III
over USB from Linux, without Armoury Crate. `README.md` covers user-facing behavior;
`docs/protocol.md` covers the wire protocol. The "Notes added by ryujin-lcd" section at the end of
`docs/protocol.md` was measured with this project and overrides the text above it where they differ.

Only the III 360 (`0b05:1aa2`) was tested. The White (`1ada`) and EVA (`1ade`) editions are accepted
but untested; the Extreme and the Ryujin II are not supported. `protocol::model_name` and
`contrib/60-ryujin.rules` list the same product ids: change them together.

## Build and test commands

Rust 1.91 or newer for the CLI, 1.95 or newer for the app and workspace checks.

```sh
cargo build --workspace
cargo test --workspace              # no cooler or display needed
cargo test cooler::tests::an_upload_matches_the_captured_sequence   # one test
cargo clippy --workspace --all-targets
cargo fmt --all --check
```

Among the application commands, only `ryujin config` works without the cooler. Every other one
talks to it through the hidraw node, and `upload` also uses the USB bulk endpoint. To validate a
change, run the checks above, not either binary, and do not restart the user service: `upload` and
`delete` change what the cooler stores. Run hardware commands only when asked.

Deploying, only when asked: `cargo install --path . --root ~/.local` installs the binary that
`contrib/ryujin.service` runs; restart that user service afterwards if it is active. Programs that
do not use this project's lock, such as liquidctl and OpenRGB, must stay off the cooler during an
upload.

Releasing, only when asked: bump `version` in both `Cargo.toml` and `app/Cargo.toml`, commit, then
push a tag `vX.Y.Z` that matches it. `.github/workflows/release.yml` checks the versions, runs fmt,
clippy and the tests, builds in Debian 12 (binaries need glibc 2.35, so they run on Ubuntu 22.04
and later) and attaches `ryujin-lcd-vX.Y.Z-x86_64-linux.tar.gz` and `SHA256SUMS` to the release.
A release written by hand before the tag keeps its notes; otherwise notes are generated.

## Architecture

- `src/lib.rs` exposes the shared modules to the CLI and the `app/` workspace member.
- `app/src/main.rs`: eframe/egui window, confirmations, refresh timer, keyboard shortcuts and
  shutdown. Two pages, Display and Sensor page, each with the panel drawing on the left. On Display
  a pick (`Pick`) or a converted file is only previewed; Apply sends it, because a screen change
  takes one to three seconds and an upload much longer (explicit apply, GNOME HIG). `pending` and
  `submit` serve both Apply and Ctrl+Enter. Sensors sets `mode` to `sensors` (Always) and starts
  updates with `service::Switch` if off. Only a successful screen change (`Outcome::Done` with
  the completed action) switches back to `auto` (When hot), not Store only or brightness.
  Brightness stays instant. `mirror.rs` draws the LCD at its real size from what the cooler reports. `gallery.rs`
  decodes the kept copies (`copies.rs`) on a thread of its own, for the slot thumbnails and the
  playing GIF; a slot without a copy can take one from its original file, which sends nothing to
  the cooler. `tray.rs` is `ryujin-app --tray`: a StatusNotifierItem (`ksni`, blocking API on
  `async-io`) that reads the coolant and the screen every ten seconds with `try_lock`, and starts
  or focuses the window; `contrib/ryujin-tray.service` starts it with the session. The icon is
  `contrib/ryujin-app.svg`; `app/assets/icon-*.png` are rasterized from it with `rsvg-convert`.
  `theme.rs` holds the palette and fonts: neutral blacks, chamfered controls and red for selection,
  focus and the single filled primary action. Destructive buttons are outlined, never filled red.
  Coolant goes from white to amber near its limit and orange at or above it. `worker.rs`
  runs one operation at a time, prepares media before taking the device lock, and drops the
  device after each command. Cancel, signals and window close all use the upload callback.
  `settings.rs` validates the form or TOML with `Config::parse` before an atomic replacement; the
  form saves itself 0.7 s after the last valid edit, the TOML editor only on Save. Display's
  `Settings::set_mode` saves just the top-level mode at once, keeping comments and other edits
  in progress. `service.rs`
  turns `ryujin run` on and off as the systemd user unit, installing `contrib/ryujin.service`
  (with `ExecStart` pointing at the `ryujin` beside the app or on `PATH`) when it is missing.

- `transport.rs`: the `Transport` trait and `Usb`, the real implementation. Commands and replies go
  through the hidraw node. File data goes through bulk OUT `0x01` with `nusb`, claimed only by an
  upload. The cooler is found by walking sysfs from `/sys/class/hidraw` to its USB parent and
  matching `protocol::model_name`.
- `protocol.rs`: pure byte builders and parsers (`Screen`, `Storage`, `Coolant`, sensor page lines,
  clock). No I/O.
- `cooler.rs`: `Cooler<T: Transport>`, every command the program sends.
  - Replies and events (`0xEE`) share one input stream. Stale reports are drained before every
    command and every bulk block, because every open hidraw handle sees every reply.
  - The firmware loses replies and events. Storage operations count as confirmed only by their
    event, never by the reply, and the storage table is read only after its refresh event. Screen
    changes are read back with `settle` instead of trusting the acknowledgement.
  - An upload records its `Stage`. After a failure, `clean_up` deletes only what that upload wrote
    and only after a confirmed close; the error says what is left in the slot. Data is padded with
    zeros to a multiple of 4096, and the padded size is the one announced (`Upload::stored_size`).
  - Storage is unreliable while a GIF plays, so uploads and deletes first switch an animation to a
    text page. Afterwards an upload shows the new file unless `--no-show`; otherwise, and on failure,
    the GIF comes back if it is still playable, or the ROG animation. A deletion is checked against
    the refreshed storage table, not its acknowledgement.
- `pending.rs`: the cooler marks a slot used as soon as a write starts, and its contents cannot be
  read back, so a used slot may hold a partial file. The slot is recorded before the write starts
  and removed once the upload is verified, in `$XDG_STATE_HOME/ryujin/pending` (default
  `~/.local/state/ryujin/pending`, re-read on every access; `Cooler::new` keeps it in memory instead).
  `show`, the daemon's idle screen and the restore after an upload or delete skip those slots.
  `show --force` plays one anyway (still only if the slot is used) and then trusts it.
- `copies.rs`: the cooler cannot send a file back and its storage table has no sizes, so a copy of
  each file this program stored is kept in `$XDG_STATE_HOME/ryujin/copies` (`gif-N.gif`,
  `jpg-N.jpg`). `Cooler` removes it before a write starts, after a verified delete and when the
  slot is found empty, and writes it only after the upload is verified. Failing to write a copy
  never fails an upload.
- Locking: one-shot commands hold an exclusive `flock` on the hidraw node (`Usb::lock`), across
  users. `ryujin run` takes it each round with `try_lock` and skips the round when busy.
  `lock.rs` allows one `ryujin run` per `$XDG_RUNTIME_DIR` (per user), not per device.
- `main.rs`: converts the input (`media.rs`) before taking the lock. Ctrl-C, SIGTERM and SIGHUP
  cancel an upload through its progress callback, which leads to the staged cleanup; `delete`
  finishes first, so the screen comes back. A failed write of upload progress or of the final
  message to the terminal must not abort or fail the upload.
- `daemon.rs` (`ryujin run`): in mode `auto`, `Thermostat` turns hot when the CPU or the water
  reaches its limit for `hold` seconds, and cool `margin` degrees below both. A missing reading keeps
  its last verdict only while hot; skipped rounds and errors restart the `hold` count. `Display`
  sends only the sensor lines that changed. It checks the panel on the first round at least 30 s
  after its last check and when switching to or from readings. While cool it adopts another
  screen instead of replacing it, except for stale sensor lines. While hot or in `sensors` mode
  it takes the panel back. Afterwards it restores the adopted ROG animation, playable GIF or
  clock (24 h; the format is not reported). A picture has no reported slot, so it and an
  unplayable GIF fall back to the configured idle screen. A missing or pending idle GIF falls
  back to the ROG animation. Errors drop the connection and retry every 5 s;
  on stop it tries to leave the idle screen up. `Watch` checks the configuration file's mtime and
  size every round and `Daemon::reload` applies a changed file (`--mode` still wins); a file that
  does not parse keeps the previous settings. Changing `idle_gif` clears the adopted screen,
  even during a hot spell. Only changes to the lines or idle GIF force a redraw.
- `sensors.rs`: water, pump and fan from the cooler; hwmon (`coretemp`/`k10temp` for `cpu`, or
  `driver/tempN` and `driver/fanN`); CPU load and RAM from `/proc`; GPU from NVML.
- `config.rs`: `$XDG_CONFIG_HOME/ryujin/config.toml` (default `~/.config/ryujin/config.toml`).
  `contrib/config.toml` is embedded with `include_str!` and is what `ryujin config` prints, so keep
  it in step with `Config::default()` and the checks in `Config::parse`.

## Code style

- Rust 2024, default `rustfmt`. `Cargo.toml` sets `unsafe_code = "forbid"`,
  `unused_must_use = "deny"` and `clippy::all = "warn"`.
- Errors use `anyhow` with `ensure!`/`bail!` and messages that tell the user what to do next.
- Comments record firmware behavior as measured on firmware `0108`. They explain retries, timeouts
  and orderings that look unnecessary: keep them when refactoring and add one when a change
  depends on measured behavior.

## Testing instructions

- `cooler::fake::Fake` (test-only) simulates the cooler, including the measured quirks: lost or
  duplicated events, stale acknowledgements, a disconnection mid-upload, a busy bulk interface.
  Changes to a handshake get a `Fake` scenario; byte builders and parsers get tests in
  `protocol.rs`.
- Under `cfg!(test)` the event and refresh timeouts shrink and the retry pause is zero; the reply
  timeout and the `settle` polling do not change.

## Safety rules

These protect the hardware and are deliberate:

- Never send pump or fan duty commands: the first one takes the pump off the motherboard header and
  runs it at maximum until set again (liquidctl#923).
- Never add a raw or passthrough command: unknown ids may reach the firmware's format or chip-write
  functions.
- Never play an empty slot, which can reset the panel. `ensure_stored` checks the storage table
  first, even for `show --force`.
- Never overwrite a used slot without `--force`.
