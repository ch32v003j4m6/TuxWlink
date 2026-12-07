//! Small bits of state kept between runs, under `$XDG_STATE_HOME/tuxwlink`
//! (default `~/.local/state/tuxwlink`).

use crate::i18n::tf;
use std::{
    fs,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
};

/// Folder the last firmware was loaded from.
const LAST_FOLDER: &str = "last-folder";
/// Interface language code (`en`, `ru` …).
const LANGUAGE: &str = "language";

fn state_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("tuxwlink"))
}

/// The remembered firmware folder, if it still exists.
pub fn last_folder() -> Option<PathBuf> {
    last_folder_in(&state_dir()?)
}

fn last_folder_in(dir: &Path) -> Option<PathBuf> {
    let raw = fs::read(dir.join(LAST_FOLDER)).ok()?;
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(raw.trim_ascii_end()));
    path.is_dir().then_some(path)
}

/// Remembers `folder` for the next "Open firmware" dialog. Failures are only
/// logged: losing this hint is harmless.
pub fn set_last_folder(folder: &Path) {
    let result = state_dir()
        .ok_or_else(|| std::io::Error::other("neither XDG_STATE_HOME nor HOME is set"))
        .and_then(|dir| set_last_folder_in(&dir, folder));
    if let Err(e) = result {
        log::debug!(target: "tuxwlink", "{}", tf("Cannot save the firmware folder: {}", &[&e]));
    }
}

fn set_last_folder_in(dir: &Path, folder: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    fs::write(dir.join(LAST_FOLDER), folder.as_os_str().as_bytes())
}

/// The language chosen in the header bar, if one was.
pub fn language() -> Option<String> {
    let raw = fs::read_to_string(state_dir()?.join(LANGUAGE)).ok()?;
    Some(raw.trim().to_string()).filter(|c| !c.is_empty())
}

/// Remembers the interface language for the next start.
pub fn set_language(code: &str) {
    let result = state_dir()
        .ok_or_else(|| std::io::Error::other("neither XDG_STATE_HOME nor HOME is set"))
        .and_then(|dir| {
            fs::create_dir_all(&dir)?;
            fs::write(dir.join(LANGUAGE), code)
        });
    if let Err(e) = result {
        log::debug!(target: "tuxwlink", "{}", tf("Cannot save the language: {}", &[&e]));
    }
}

/// Flash and automatic-flashing options: `key=value` lines.
const SETTINGS: &str = "settings";

/// The saved options (empty at the first start).
pub fn settings() -> std::collections::HashMap<String, String> {
    state_dir()
        .and_then(|dir| fs::read_to_string(dir.join(SETTINGS)).ok())
        .map(|text| parse_settings(&text))
        .unwrap_or_default()
}

fn parse_settings(text: &str) -> std::collections::HashMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

/// Saves the options, sorted by key.
pub fn set_settings(values: &[(&str, String)]) {
    let mut lines: Vec<String> = values.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    lines.sort();
    let result = state_dir()
        .ok_or_else(|| std::io::Error::other("neither XDG_STATE_HOME nor HOME is set"))
        .and_then(|dir| {
            fs::create_dir_all(&dir)?;
            fs::write(dir.join(SETTINGS), lines.concat())
        });
    if let Err(e) = result {
        log::debug!(target: "tuxwlink", "{}", tf("Cannot save the settings: {}", &[&e]));
    }
}

/// Where automatic flashing writes its CSV reports:
/// `$XDG_DATA_HOME/tuxwlink/reports` (default `~/.local/share/...`).
pub fn reports_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    Some(base.join("tuxwlink").join("reports"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_settings_lines() {
        let s = super::parse_settings("verify=true\nauto_settle_ms = 500\njunk\n");
        assert_eq!(s.get("verify").map(String::as_str), Some("true"));
        assert_eq!(s.get("auto_settle_ms").map(String::as_str), Some("500"));
        assert_eq!(s.len(), 2);
    }

    use super::*;

    #[test]
    fn remembers_existing_folder_only() {
        let dir = std::env::temp_dir().join(format!("tuxwlink-state-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(last_folder_in(&dir), None);

        let fw = dir.join("firmware dir");
        fs::create_dir_all(&fw).unwrap();
        set_last_folder_in(&dir.join("state"), &fw).unwrap();
        assert_eq!(last_folder_in(&dir.join("state")), Some(fw.clone()));

        // A folder that has since been removed is not offered.
        fs::remove_dir_all(&fw).unwrap();
        assert_eq!(last_folder_in(&dir.join("state")), None);
        let _ = fs::remove_dir_all(&dir);
    }
}
