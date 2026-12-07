//! USB access through udev. A WCH-Link is opened through usbfs
//! (`/dev/bus/usb/BBB/DDD`), which belongs to root unless a udev rule gives
//! the user access. The program looks for such a rule in every directory
//! udev reads, offers to install its own when one is missing, and can remove
//! it again. Both run through `pkexec`: the desktop asks for the
//! administrator password. When that is not possible, the commands to run in
//! a terminal are shown instead.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::i18n::{t as tr, tf};

/// The rule file the program installs.
pub const RULE_FILE: &str = "/etc/udev/rules.d/50-wch-link.rules";

/// Its contents: access for the logged-in user to both probe modes.
pub const RULES: &str = include_str!("../packaging/50-wch-link.rules");

/// The USB ids of a WCH-Link: RV mode (RISC-V) and DAP mode (ARM).
pub const VENDOR: u16 = 0x1a86;
pub const PID_RV: u16 = 0x8010;
pub const PID_DAP: u16 = 0x8012;

/// The directories udev reads rules from.
const RULE_DIRS: [&str; 5] = [
    "/etc/udev/rules.d",
    "/run/udev/rules.d",
    "/usr/local/lib/udev/rules.d",
    "/usr/lib/udev/rules.d",
    "/lib/udev/rules.d",
];

/// Reloads the rules and applies them to the connected probes, so neither a
/// replug nor a new login is needed.
const APPLY: &str = "udevadm control --reload-rules
udevadm trigger --subsystem-match=usb --attr-match=idVendor=1a86 || true
udevadm settle --timeout=5 || true
";

/// "WCH-Link, RV mode (1a86:8010)".
pub fn describe(pid: u16) -> String {
    let mode = if pid == PID_DAP { "DAP" } else { "RV" };
    tf(
        "WCH-Link, {} mode ({})",
        &[&mode, &format!("{VENDOR:04x}:{pid:04x}")],
    )
}

/// Probe modes (product ids) no installed rule gives access to.
pub fn uncovered() -> Vec<u16> {
    let files = rule_files();
    [PID_RV, PID_DAP]
        .into_iter()
        .filter(|&pid| !files.iter().any(|(_, text)| covers(text, VENDOR, pid)))
        .collect()
}

/// The rule file that gives access to both probe modes: the program's own
/// if it is installed, else the first other one (from a vendor package,
/// PlatformIO …).
pub fn covering_file() -> Option<PathBuf> {
    let files = rule_files();
    let both = |text: &str| [PID_RV, PID_DAP].iter().all(|&p| covers(text, VENDOR, p));
    files
        .iter()
        .find(|(path, text)| path == Path::new(RULE_FILE) && both(text))
        .or_else(|| files.iter().find(|(_, text)| both(text)))
        .map(|(path, _)| path.clone())
}

/// The program's rule file exists.
pub fn rule_installed() -> bool {
    Path::new(RULE_FILE).is_file()
}

/// True for root, who needs no rule.
pub fn is_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
}

/// Why [`install`] or [`remove`] failed.
#[derive(Debug, PartialEq, Eq)]
pub enum RootError {
    /// The user closed the password dialog or the password was wrong.
    Cancelled,
    /// No `pkexec` (or no polkit agent): it has to be done by hand.
    Unavailable(String),
    Failed(String),
}

impl RootError {
    /// For the log and the error dialog.
    pub fn message(&self) -> String {
        match self {
            RootError::Cancelled => tr("Authorisation was cancelled or refused").into(),
            RootError::Unavailable(e) | RootError::Failed(e) => e.clone(),
        }
    }
}

/// Writes [`RULE_FILE`] as root through `pkexec`, reloads the rules and
/// applies them to the connected probes. Blocks until the user answers the
/// password dialog.
pub fn install() -> Result<(), RootError> {
    // `$1` the rules, `$2` the file.
    let script = format!("set -e\nprintf '%s' \"$1\" > \"$2\"\nchmod 0644 \"$2\"\n{APPLY}");
    as_root(&script, &[RULES, RULE_FILE])?;
    if rule_installed() {
        Ok(())
    } else {
        Err(RootError::Failed(tf("{} was not written", &[&RULE_FILE])))
    }
}

/// Deletes [`RULE_FILE`] as root through `pkexec` and applies the rules
/// again: the probes go back to root only (the session's access to a probe
/// that is plugged in may stay until it is plugged in again).
pub fn remove() -> Result<(), RootError> {
    let script = format!("set -e\nrm -f \"$1\"\n{APPLY}");
    as_root(&script, &[RULE_FILE])?;
    if rule_installed() {
        Err(RootError::Failed(tf("{} was not deleted", &[&RULE_FILE])))
    } else {
        Ok(())
    }
}

/// Runs a shell script as root through `pkexec`.
fn as_root(script: &str, args: &[&str]) -> Result<(), RootError> {
    let out = Command::new("pkexec")
        .args(["/bin/sh", "-c", script, "sh"])
        .args(args)
        .output()
        .map_err(|e| RootError::Unavailable(format!("pkexec: {e}")))?;
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    match out.status.code() {
        Some(0) => Ok(()),
        // 126: the dialog was dismissed; 127: not authorised or no agent.
        Some(126) => Err(RootError::Cancelled),
        Some(127) if stderr.is_empty() || stderr.contains("Not authorized") => {
            Err(RootError::Cancelled)
        }
        Some(127) => Err(RootError::Unavailable(stderr)),
        _ => Err(RootError::Failed(if stderr.is_empty() {
            format!("pkexec: {}", out.status)
        } else {
            stderr
        })),
    }
}

/// The commands that install the rule by hand in a terminal.
pub fn manual_install_commands() -> String {
    format!(
        "sudo tee {RULE_FILE} > /dev/null <<'EOF'\n{RULES}EOF\n\
         sudo udevadm control --reload-rules\n\
         sudo udevadm trigger --subsystem-match=usb --attr-match=idVendor=1a86\n"
    )
}

/// The commands that remove the rule by hand in a terminal.
pub fn manual_remove_commands() -> String {
    format!(
        "sudo rm -f {RULE_FILE}\n\
         sudo udevadm control --reload-rules\n\
         sudo udevadm trigger --subsystem-match=usb --attr-match=idVendor=1a86\n"
    )
}

/// Path and text of every rule file udev reads. A file in an earlier
/// directory hides one of the same name in a later one, as in udev.
fn rule_files() -> Vec<(PathBuf, String)> {
    let mut out: Vec<(PathBuf, String)> = Vec::new();
    for dir in RULE_DIRS {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            let hidden = out.iter().any(|(p, _)| p.file_name() == path.file_name());
            if !hidden
                && path.extension().is_some_and(|x| x == "rules")
                && let Ok(text) = std::fs::read_to_string(&path)
            {
                out.push((path, text));
            }
        }
    }
    out
}

/// True when a rule of `text` gives access (a mode, a group or `uaccess`)
/// to the device: it matches the vendor and either the product or any
/// product.
fn covers(text: &str, vendor: u16, product: u16) -> bool {
    let vendor = format!("{vendor:04x}");
    let product = format!("{product:04x}");
    let mut logical = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(head) = line.strip_suffix('\\') {
            logical.push_str(head);
            logical.push(' ');
            continue;
        }
        logical.push_str(line);
        let rule = std::mem::take(&mut logical).to_ascii_lowercase();
        if rule.starts_with('#') {
            continue;
        }
        let grants = rule.contains("mode=")
            || rule.contains("mode:=")
            || rule.contains("group=")
            || rule.contains("group:=")
            || rule.contains("uaccess");
        if !grants {
            continue;
        }
        let vendor_ok = matches_value(&rule, "idvendor", &vendor) == Some(true);
        let product_ok = matches_value(&rule, "idproduct", &product).unwrap_or(true);
        if vendor_ok && product_ok {
            return true;
        }
    }
    false
}

/// `Some(true)` when the rule tests `key=="value"` (`ATTR{key}`,
/// `ATTRS{key}` spelling, `*` and `?` globs, `|` alternatives),
/// `Some(false)` when it tests another value, `None` when it does not test
/// the key.
fn matches_value(rule: &str, key: &str, value: &str) -> Option<bool> {
    let mut found = None;
    let mut rest = rule;
    while let Some(at) = rest.find(key) {
        let after = rest[at + key.len()..].trim_start_matches('}').trim_start();
        rest = &rest[at + key.len()..];
        let Some(after) = after.strip_prefix("==") else {
            continue;
        };
        let Some(quoted) = after.trim_start().strip_prefix('"') else {
            continue;
        };
        let Some(end) = quoted.find('"') else {
            continue;
        };
        let ok = quoted[..end].split('|').any(|p| glob(p.trim(), value));
        found = Some(found.unwrap_or(false) || ok);
    }
    found
}

/// `*` and `?` patterns.
fn glob(pattern: &str, text: &str) -> bool {
    fn go(p: &[u8], t: &[u8]) -> bool {
        match (p.first(), t.first()) {
            (None, None) => true,
            (Some(b'*'), _) => go(&p[1..], t) || (!t.is_empty() && go(p, &t[1..])),
            (Some(b'?'), Some(_)) => go(&p[1..], &t[1..]),
            (Some(a), Some(b)) if a == b => go(&p[1..], &t[1..]),
            _ => false,
        }
    }
    go(pattern.as_bytes(), text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_rules_cover_both_modes() {
        assert!(covers(RULES, VENDOR, PID_RV));
        assert!(covers(RULES, VENDOR, PID_DAP));
        assert!(!covers(RULES, VENDOR, 0x7523));
    }

    #[test]
    fn vendor_only_and_globs() {
        let any = r#"SUBSYSTEMS=="usb", ATTRS{idVendor}=="1a86", GROUP="plugdev""#;
        assert!(covers(any, VENDOR, PID_DAP));
        let glob = r#"ATTRS{idVendor}=="1a86", ATTRS{idProduct}=="801?|55d4", MODE="660""#;
        assert!(covers(glob, VENDOR, PID_RV));
        assert!(!covers(glob, 0x0451, PID_RV));
    }

    #[test]
    fn rules_without_access_or_commented_do_not_count() {
        let ignore =
            r#"ATTRS{idVendor}=="1a86", ATTRS{idProduct}=="8010", ENV{ID_MM_DEVICE_IGNORE}="1""#;
        assert!(!covers(ignore, VENDOR, PID_RV));
        let commented = r#"# ATTR{idVendor}=="1a86", ATTR{idProduct}=="8010", MODE="0666""#;
        assert!(!covers(commented, VENDOR, PID_RV));
        let continued = "ATTR{idVendor}==\"1a86\", \\\n  ATTR{idProduct}==\"8012\", MODE=\"0666\"";
        assert!(covers(continued, VENDOR, PID_DAP));
    }

    #[test]
    fn manual_commands_name_the_file() {
        assert!(manual_install_commands().contains(RULE_FILE));
        assert!(manual_install_commands().contains("8012"));
        assert!(manual_remove_commands().contains(RULE_FILE));
    }

    /// What this system has: `cargo test system_report -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn system_report() {
        println!(
            "root: {}\nown rule: {}\ncovered by: {:?}\nuncovered: {:?}",
            is_root(),
            rule_installed(),
            covering_file(),
            uncovered()
        );
    }
}
