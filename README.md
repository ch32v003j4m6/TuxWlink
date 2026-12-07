# TuxWLink

A GNOME-style (libadwaita look) desktop front end for
[wlink](https://github.com/ch32-rs/wlink), the WCH-Link flasher for WCH's
RISC-V MCUs (CH32V003/V103/V20x/V30x, CH32X035, CH32L103, CH5xx …).
Written in Rust with [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui).
**Wayland only.**

## Features

- **Flash** ELF, Intel HEX and raw binaries (drag a file onto the window or press Ctrl+O).
  The gear next to the Flash button opens the options popover: erase before writing,
  read-back verify, reset-and-run and SDI print; the active steps are summarised
  under the button.
- **Probe** menu (the USB button in the Probe row): model, firmware, USB selector, RV ⇄ DAP
  switch and 3.3 V / 5 V target power.
- **Target** (detect chip, chip ID, flash size, UID, read protection) and
  **Maintenance** (reset, erase by debug interface / power cycle / RST pin, read
  protection lock/unlock) sit above the Flash button and are dimmed until a probe
  in RV mode is connected.
- **Log** at the bottom of the window with wlink's own messages, optional verbose
  output, copy and clear.
- **Languages**: English, Deutsch, Español, Français, Português, Русский, 中文 —
  the button at the left of the header bar. The choice is kept in
  `$XDG_STATE_HOME/tuxwlink/language`; at the first start the system locale
  (`LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, `LANG`) decides. Translations live in
  `assets/lang/*.lng` (`EN:>` English text, `XX:>` translation) and are built in;
  `cargo test` checks that every text in the code is translated in every file.
- Probe hot-plug detection, light/dark theme following the desktop, client-side
  decorations with GNOME-like header bar, popovers and alert dialogs.

## Build

Rust 1.100 or newer (edition 2024). System libraries (Debian/Ubuntu names):

```sh
sudo apt install libudev-dev libxkbcommon-dev libwayland-dev libvulkan-dev libfontconfig-dev
cargo build --release
./target/release/tuxwlink
```

The probe enumerates as `1a86:8010` in RV mode and `1a86:8012` in DAP mode, and
both need a udev rule. When the app cannot open a probe, a banner at the top of the
window (and the Probe menu) offers **Install Rules…** (writes the rules through `pkexec`, no replug needed)
and **Copy Command**. Manually:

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
