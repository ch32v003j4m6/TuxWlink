//! Icons compiled into the binary.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

pub struct Assets;

const ICONS: &[&str] = &[
    "icons/app-icon.svg",
    "icons/auto-flash.svg",
    "icons/check.svg",
    "icons/chip.svg",
    "icons/dialog-error.svg",
    "icons/dialog-info.svg",
    "icons/dialog-ok.svg",
    "icons/dialog-warning.svg",
    "icons/document.svg",
    "icons/document-large.svg",
    "icons/edit-clear.svg",
    "icons/edit-copy.svg",
    "icons/emblem-system.svg",
    "icons/flash.svg",
    "icons/folder-open.svg",
    "icons/document-open-recent.svg",
    "icons/go-next.svg",
    "icons/help-about.svg",
    "icons/lock.svg",
    "icons/media-playback-stop.svg",
    "icons/open-menu.svg",
    "icons/pan-down.svg",
    "icons/power.svg",
    "icons/spinner.svg",
    "icons/swap.svg",
    "icons/system-reboot.svg",
    "icons/terminal.svg",
    "icons/unlock.svg",
    "icons/usb.svg",
    "icons/window-close.svg",
    "icons/window-maximize.svg",
    "icons/window-minimize.svg",
];

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let bytes: &'static [u8] = match path {
            "icons/app-icon.svg" => include_bytes!("../assets/icons/app-icon.svg"),
            "icons/auto-flash.svg" => include_bytes!("../assets/icons/auto-flash.svg"),
            "icons/check.svg" => include_bytes!("../assets/icons/check.svg"),
            "icons/chip.svg" => include_bytes!("../assets/icons/chip.svg"),
            "icons/dialog-error.svg" => include_bytes!("../assets/icons/dialog-error.svg"),
            "icons/dialog-info.svg" => include_bytes!("../assets/icons/dialog-info.svg"),
            "icons/dialog-ok.svg" => include_bytes!("../assets/icons/dialog-ok.svg"),
            "icons/dialog-warning.svg" => include_bytes!("../assets/icons/dialog-warning.svg"),
            "icons/document.svg" => include_bytes!("../assets/icons/document.svg"),
            "icons/document-large.svg" => include_bytes!("../assets/icons/document-large.svg"),
            "icons/edit-clear.svg" => include_bytes!("../assets/icons/edit-clear.svg"),
            "icons/edit-copy.svg" => include_bytes!("../assets/icons/edit-copy.svg"),
            "icons/emblem-system.svg" => include_bytes!("../assets/icons/emblem-system.svg"),
            "icons/flash.svg" => include_bytes!("../assets/icons/flash.svg"),
            "icons/folder-open.svg" => include_bytes!("../assets/icons/folder-open.svg"),
            "icons/document-open-recent.svg" => {
                include_bytes!("../assets/icons/document-open-recent.svg")
            }
            "icons/go-next.svg" => include_bytes!("../assets/icons/go-next.svg"),
            "icons/help-about.svg" => include_bytes!("../assets/icons/help-about.svg"),
            "icons/lock.svg" => include_bytes!("../assets/icons/lock.svg"),
            "icons/media-playback-stop.svg" => {
                include_bytes!("../assets/icons/media-playback-stop.svg")
            }
            "icons/open-menu.svg" => include_bytes!("../assets/icons/open-menu.svg"),
            "icons/pan-down.svg" => include_bytes!("../assets/icons/pan-down.svg"),
            "icons/power.svg" => include_bytes!("../assets/icons/power.svg"),
            "icons/spinner.svg" => include_bytes!("../assets/icons/spinner.svg"),
            "icons/swap.svg" => include_bytes!("../assets/icons/swap.svg"),
            "icons/system-reboot.svg" => include_bytes!("../assets/icons/system-reboot.svg"),
            "icons/terminal.svg" => include_bytes!("../assets/icons/terminal.svg"),
            "icons/unlock.svg" => include_bytes!("../assets/icons/unlock.svg"),
            "icons/usb.svg" => include_bytes!("../assets/icons/usb.svg"),
            "icons/window-close.svg" => include_bytes!("../assets/icons/window-close.svg"),
            "icons/window-maximize.svg" => include_bytes!("../assets/icons/window-maximize.svg"),
            "icons/window-minimize.svg" => include_bytes!("../assets/icons/window-minimize.svg"),
            _ => return Ok(None),
        };
        Ok(Some(Cow::Borrowed(bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|p| p.starts_with(path))
            .map(|p| SharedString::from(*p))
            .collect())
    }
}
