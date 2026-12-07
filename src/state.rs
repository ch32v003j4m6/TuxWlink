//! Small bits of state kept between runs, under `$XDG_STATE_HOME/tuxwlink`
//! (default `~/.local/state/tuxwlink`).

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
        log::debug!(target: "tuxwlink", "Cannot save the firmware folder: {e}");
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
        log::debug!(target: "tuxwlink", "Cannot save the language: {e}");
    }
}

#[cfg(test)]
mod tests {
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
