# TuxWLink

A GNOME-style (libadwaita look) desktop front end for
[wlink](https://github.com/ch32-rs/wlink), the WCH-Link flasher for WCH's
RISC-V MCUs (CH32V003/V103/V20x/V30x, CH32X035, CH32L103, CH5xx …).
Written in Rust with [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui).
**Wayland only.**

<img src="img/app.png" width="600" alt="TuxWLink: a CH32V003 flashed and read-protected in automatic mode">

## Features

- **Flash** ELF, Intel HEX and raw binaries (drag a file onto the window or press Ctrl+O).
  The gear next to the Flash button opens the options popover: erase before writing,
  read-back verify, **enable read protection** after writing (verify runs first),
  reset-and-run and SDI print; the active steps are summarised under the button.
  Options are kept between runs.
- **Recent firmware**: the clock button next to *Open…* lists the last ten files
  opened, newest first (files that no longer exist are left out).
- **Automatic (production) flashing**: the **Auto** button next to Flash flashes
  every chip that is connected to the probe, once. The probe stays open and asks
  every 0.25 s whether a chip answers on SWD/SDI (one attach command, ~80 ms, no
  retries); a chip that keeps answering for the *connect delay* (0.2–2 s, against
  contact bounce in a fixture) is identified (family, UID, read protection) and
  flashed with the current options: erase, write, verify, **read protection**,
  reset. Then the run waits until the chip has stopped answering for three polls
  before it takes the next one, so a chip left in the fixture is never flashed
  twice. Chips that are already protected are skipped, or erased and flashed when
  *Re-flash protected chips* is on. The status line shows the last result and
  ✓/✕ counters; optional sounds mark success and failure, and every chip is
  appended to `~/.local/share/tuxwlink/reports/flash-YYYY-MM-DD.csv` (time,
  result, chip, UID, firmware, CRC32, message). With *Only chips like the first
  one* (on by default) the first flashed chip sets the model of the batch, shown
  in the status line; a chip of another model fails instead of being flashed.
  The chip family is always detected, there is no chip picker. **Stop** ends
  the run after the chip being flashed. The options are kept between runs.
- **Probe** menu (the USB button in the Probe row): model, firmware, USB selector, RV ⇄ DAP
  switch and 3.3 V / 5 V target power.
- **Chip**: one row that keeps its height before and after **Detect**, so nothing
  below it moves: model and flash size, UID (with a copy button) and the read
  protection state; chip ID and the other details go to the log. The chip family
  is always detected, there is no chip picker. **Maintenance** below it: reset,
  unlock and lock read protection, and erase — the erase dialog asks how: by the
  debug interface, by a power cycle or by the RST pin. Both rows are dimmed until
  a probe in RV mode is connected (maintenance until a chip is detected).
- **Log** at the bottom of the window, optional verbose output, copy and clear.
  wlink's English messages are shown in the interface language as well (60
  known message forms; register dumps and raw codes stay as they are).
- Buttons that show only an icon (narrow window, long translations) name their
  action in a tooltip.
- **Languages**: English, Deutsch, Español, Français, Português, Русский, 中文 —
  the button at the left of the header bar; the log is translated too. The choice is kept in
  `$XDG_STATE_HOME/tuxwlink/language`; at the first start the system locale
  (`LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, `LANG`) decides. Translations live in
  `assets/lang/*.lng` (`EN:>` English text, `XX:>` translation) and are built in;
  `cargo test` checks that every text in the code is translated in every file.
- Probe hot-plug detection, light/dark theme following the desktop, client-side
  decorations with GNOME-like header bar, popovers and alert dialogs.

## Download

[Releases](https://github.com/ch32v003j4m6/TuxWlink/releases) have an AppImage
(`chmod +x TuxWLink-*.AppImage` and run it) and an archive with the binary and
`install.sh` (installs to `~/.local`). They are built on Ubuntu 22.04 by GitHub
Actions (`.github/workflows/release.yml`, on every `v*` tag) and need glibc 2.35
or newer (Ubuntu 22.04+, Debian 12+, Fedora 36+) and a Wayland session.
`packaging/package.sh` makes the same files from a local build.

## Build

Rust 1.100 or newer (edition 2024). System libraries (Debian/Ubuntu names):

```sh
sudo apt install libudev-dev libxkbcommon-dev libwayland-dev libvulkan-dev libfontconfig-dev
cargo build --release
./target/release/tuxwlink
```

The probe enumerates as `1a86:8010` in RV mode and `1a86:8012` in DAP mode, and
both need a udev rule. At start the app reads every rule directory udev uses
(`/etc`, `/run`, `/usr/local/lib`, `/usr/lib`, `/lib` `…/udev/rules.d`) and checks
that some rule grants access (`MODE`, `GROUP` or `uaccess`) to both ids. If not, it
offers to install `/etc/udev/rules.d/50-wch-link.rules` through `pkexec` (no replug
needed); the same happens once when a connected probe cannot be opened. The main
menu shows which rule gives access and can install or remove the app's own rule.
When `pkexec` is not available, a dialog shows the terminal commands to copy.
Manually:

```sh
sudo cp packaging/50-wch-link.rules /etc/udev/rules.d/
sudo udevadm control --reload && sudo udevadm trigger
```

## Environment

| Variable | Effect |
|---|---|
| `TUXWLINK_COLOR_SCHEME=light\|dark` | Override the desktop colour scheme |

Keyboard: Ctrl+O open firmware, Ctrl+Enter flash, F5 / Ctrl+R search for probes,
Esc closes popovers and dialogs, Ctrl+Q quits.

## Notes

- Progress during writing advances per section: wlink's `write_flash` does not expose
  byte-level progress to library users.
- `vendor/` holds three upstream crates with small patches:
  `gpui` and `gpui_media` relax a macOS-only `core-foundation = "=0.10.0"` pin that
  conflicts with `nusb` (used by wlink), and `xattr 0.2.3` maps `ENOATTR` to
  `ENODATA` on Linux, since current `libc` no longer defines it there. `gpui` also
  gains `WindowOptions::window_max_size` (Wayland `xdg_toplevel.set_max_size`),
  used to keep the window height fixed; only the width can be resized. Min and max
  sizes are sent with the client-side shadow inset subtracted, since xdg-shell
  applies them to the window geometry (upstream gpui sends them unadjusted).
  `PathPromptOptions::current_folder` passes a start folder to the XDG file-chooser
  portal, so the Open dialog starts in the folder of the last loaded firmware
  (remembered in `$XDG_STATE_HOME/tuxwlink/last-folder`, default
  `~/.local/state/tuxwlink/`).
- UI fonts prefer families with static bold faces (Noto Sans, Inter …): gpui 0.2
  does not apply the weight axis of variable fonts such as Adwaita Sans.

## License

Apache License 2.0, see [LICENSE](LICENSE). The crates in `vendor/` keep their own
licenses (`gpui`, `gpui_media`: Apache-2.0; `xattr`: MIT or Apache-2.0); the files
changed there are listed in the notes above.
