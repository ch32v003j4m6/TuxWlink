//! Blocking wlink operations, run one at a time on a background thread.
//!
//! Every job reports through [`crate::events`]: progress steps while it runs,
//! then exactly one `Finished`. wlink's own `log` output reaches the UI console
//! through the logger.

use std::{
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};
use wlink::{
    RiscvChip,
    commands::{self, Speed, control::SetPower},
    firmware::{Firmware, read_firmware_from_file},
    operations::ProbeSession,
    probe::{ProbeMode, WchLink},
    usb_device::DeviceSelector,
};

use crate::{
    events::{AppEvent, emit},
    i18n::{t as tr, tf},
};

/// What the UI knows about an attached probe.
#[derive(Clone, Debug)]
pub struct ProbeEntry {
    /// Value for [`DeviceSelector::from_str`].
    pub selector: String,
    /// Short name for lists, e.g. "WCH-Link #0".
    pub label: String,
    pub mode: ProbeMode,
    pub details: Option<ProbeDetails>,
    /// Why the probe could not be opened, if it could not.
    pub error: Option<String>,
    /// The user may not open this probe's USB device node (missing udev rule).
    pub no_access: bool,
}

#[derive(Clone, Debug)]
pub struct ProbeDetails {
    pub variant: String,
    pub firmware: String,
    pub supports_power: bool,
    pub supports_sdi: bool,
    pub supports_mode_switch: bool,
}

/// Result of a target detection.
#[derive(Clone, Debug)]
pub struct TargetInfo {
    pub family: RiscvChip,
    pub chip_name: Option<String>,
    pub chip_id: u32,
    pub flash_kb: Option<u16>,
    pub uid: Option<String>,
    pub read_protected: Option<bool>,
}

/// Probe + target settings shared by every job that talks to a chip.
#[derive(Clone, Debug)]
pub struct Conn {
    pub selector: String,
    pub chip: Option<RiscvChip>,
    pub speed: Speed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EraseMethod {
    /// Erase through the debug interface.
    Default,
    /// Cut target power from the probe, then erase.
    PowerOff,
    /// Hold the target in reset via the RST pin, then erase.
    PinRst,
}

#[derive(Clone, Debug)]
pub struct FlashOptions {
    pub path: PathBuf,
    /// Only used for raw binaries; ELF/HEX carry their own addresses.
    pub address: Option<u32>,
    pub erase: bool,
    pub verify: bool,
    pub run: bool,
    pub sdi_print: bool,
}

#[derive(Clone, Debug)]
pub enum Job {
    Scan,
    Detect(Conn),
    Flash(Conn, FlashOptions),
    Erase(Conn, EraseMethod),
    Protect(Conn, bool),
    Reset(Conn),
    Power {
        selector: String,
        cmd: SetPower,
    },
    ModeSwitch {
        selector: String,
        to_dap: bool,
    },
    /// Install udev rules for both probe modes through pkexec.
    InstallUdevRules,
}

/// Starts `job` on its own thread.
pub fn spawn(job: Job) {
    thread::Builder::new()
        .name("wlink-job".into())
        .spawn(move || {
            let result = run(job);
            match result {
                Ok(message) => emit(AppEvent::Finished { ok: true, message }),
                Err(err) => {
                    let message = friendly_error(&err);
                    log::error!(target: "tuxwlink", "{message}");
                    emit(AppEvent::Finished { ok: false, message })
                }
            }
        })
        .expect("spawn worker thread");
}

fn run(job: Job) -> Result<String> {
    match job {
        Job::Scan => {
            let probes = scan()?;
            let n = probes.len();
            emit(AppEvent::Probes(probes));
            Ok(match n {
                0 => tr("No WCH-Link found").into(),
                1 => tr("Found 1 probe").into(),
                n => tf("Found {} probes", &[&n]),
            })
        }
        Job::Detect(conn) => {
            step(tr("Attaching target"), 0.3);
            let mut sess = attach(&conn)?;
            let res = detect(&mut sess);
            finish_session(&mut sess, true, res).map(|info| {
                let msg = tf(
                    "Detected {}",
                    &[&info
                        .chip_name
                        .clone()
                        .unwrap_or_else(|| format!("{:?}", info.family))],
                );
                emit(AppEvent::Target(info));
                msg
            })
        }
        Job::Flash(conn, opts) => flash(conn, opts),
        Job::Erase(conn, method) => erase(conn, method),
        Job::Protect(conn, protect) => {
            step(tr("Attaching target"), 0.2);
            let mut sess = attach(&conn)?;
            if !sess.chip_family.support_flash_protect() {
                let fam = sess.chip_family;
                let _ = sess.detach_chip();
                bail!(
                    "{}",
                    tf(
                        "{} does not support flash protection",
                        &[&format!("{fam:?}")]
                    )
                );
            }
            step(
                if protect {
                    tr("Protecting flash")
                } else {
                    tr("Removing protection")
                },
                0.5,
            );
            let res = if protect {
                sess.protect_flash()
            } else {
                sess.unprotect_flash()
            };
            finish_session(&mut sess, true, res.map_err(Into::into))?;
            Ok(if protect {
                tr("Flash read-protected").into()
            } else {
                tr("Flash protection removed").into()
            })
        }
        Job::Reset(conn) => {
            step(tr("Attaching target"), 0.3);
            let mut sess = attach(&conn)?;
            step(tr("Resetting"), 0.7);
            let res = sess.soft_reset().map_err(Into::into);
            finish_session(&mut sess, true, res)?;
            Ok(tr("Target reset and running").into())
        }
        Job::Power { selector, cmd } => {
            step(tr("Switching power"), 0.5);
            WchLink::set_power_output_enabled(selector_of(&selector)?, cmd)?;
            Ok(match cmd {
                SetPower::Enable3v3 => tr("3.3 V output enabled"),
                SetPower::Disable3v3 => tr("3.3 V output disabled"),
                SetPower::Enable5v => tr("5 V output enabled"),
                SetPower::Disable5v => tr("5 V output disabled"),
            }
            .into())
        }
        Job::InstallUdevRules => {
            step(tr("Waiting for authorisation"), 0.3);
            install_udev_rules()?;
            step(tr("Re-reading probes"), 0.8);
            thread::sleep(Duration::from_millis(800));
            emit(AppEvent::Probes(scan()?));
            Ok(tr("udev rules installed").into())
        }
        Job::ModeSwitch { selector, to_dap } => {
            step(tr("Switching probe mode"), 0.3);
            let sel = selector_of(&selector)?;
            if to_dap {
                WchLink::switch_from_rv_to_dap(sel)?;
            } else {
                WchLink::switch_from_dap_to_rv(sel)?;
            }
            step(tr("Waiting for the probe to re-enumerate"), 0.6);
            thread::sleep(Duration::from_millis(1800));
            let probes = scan()?;
            emit(AppEvent::Probes(probes));
            Ok(if to_dap {
                tr("Probe switched to DAP mode").into()
            } else {
                tr("Probe switched to RV mode").into()
            })
        }
    }
}

fn step(label: &str, fraction: f32) {
    emit(AppEvent::Progress {
        label: label.to_string(),
        fraction,
    });
}

fn selector_of(s: &str) -> Result<DeviceSelector> {
    s.parse::<DeviceSelector>().map_err(|e| anyhow!(e))
}

fn scan() -> Result<Vec<ProbeEntry>> {
    let choices = WchLink::probe_choices()?;
    let blocked = inaccessible_probes();
    log::debug!(
        target: "tuxwlink",
        "USB scan: {} WCH-Link device(s) (1a86:{PID_RV:04x} RV, 1a86:{PID_DAP:04x} DAP)",
        choices.len()
    );
    let mut out = Vec::with_capacity(choices.len());
    for (i, choice) in choices.into_iter().enumerate() {
        let label = format!("WCH-Link #{i}");
        let mut entry = ProbeEntry {
            selector: choice.selector.clone(),
            label,
            mode: choice.mode,
            details: None,
            error: None,
            no_access: lacks_access(&blocked, choice.mode, &choice.selector),
        };
        log::debug!(
            target: "tuxwlink",
            "{}: {:?} mode, selector {}{}",
            entry.label,
            choice.mode,
            choice.selector,
            if entry.no_access { ", no access" } else { "" }
        );
        if entry.no_access {
            entry.error = Some(no_access_message(choice.mode));
        } else if choice.mode == ProbeMode::Rv {
            match selector_of(&choice.selector).and_then(|s| Ok(WchLink::open_nth(s)?)) {
                Ok(probe) => {
                    let info = probe.info;
                    let (major, minor) = info.display_version();
                    log::debug!(target: "tuxwlink", "{}: {:?}", entry.label, info);
                    entry.details = Some(ProbeDetails {
                        variant: info.variant.to_string(),
                        firmware: format!("v{major}.{minor} (code {})", info.version_code()),
                        supports_power: info.variant.support_power_funcs(),
                        supports_sdi: info.variant.support_sdi_print(),
                        supports_mode_switch: info.variant.support_switch_mode(),
                    });
                }
                Err(e) => entry.error = Some(friendly_error(&e)),
            }
        }
        out.push(entry);
    }
    Ok(out)
}

fn attach(conn: &Conn) -> Result<ProbeSession> {
    let probe = WchLink::open_nth(selector_of(&conn.selector)?)?;
    Ok(ProbeSession::attach(probe, conn.chip, conn.speed)?)
}

/// Always detaches (unless told not to), keeping the job's own error primary.
fn finish_session<T>(sess: &mut ProbeSession, detach: bool, res: Result<T>) -> Result<T> {
    if detach && let Err(e) = sess.detach_chip() {
        match res {
            Ok(_) => return Err(e.into()),
            Err(orig) => {
                log::warn!(target: "tuxwlink", "Detach also failed: {e}");
                return Err(orig);
            }
        }
    }
    res
}

fn detect(sess: &mut ProbeSession) -> Result<TargetInfo> {
    step(tr("Reading chip identity"), 0.5);
    // A fresh attach returns the chip id; ProbeSession does not keep it.
    sess.detach_chip()?;
    let resp = sess.probe.send_command(commands::control::AttachChip)?;
    let family = sess.chip_family;
    let mut info = TargetInfo {
        family,
        chip_name: wlink::chips::chip_id_to_chip_name(resp.chip_id).map(str::to_string),
        chip_id: resp.chip_id,
        flash_kb: None,
        uid: None,
        read_protected: None,
    };
    if family.support_query_info() {
        step(tr("Reading electronic signature"), 0.7);
        let mut esig = sess.probe.send_command(commands::GetChipInfo {
            family_byte: family as u8,
        })?;
        esig.fill_unprogrammed_flash_size(family.fixed_flash_size_kb());
        info.flash_kb = Some(esig.flash_size_kb);
        let bytes: Vec<u8> = esig.uid.iter().flat_map(|w| w.to_ne_bytes()).collect();
        info.uid = Some(
            bytes
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join("-"),
        );
    }
    if family.support_flash_protect() {
        let flag = sess
            .probe
            .send_command(commands::ConfigChip::CheckReadProtect)?;
        info.read_protected = Some(flag == commands::ConfigChip::FLAG_READ_PROTECTED);
    }
    Ok(info)
}

/// Firmware summary for the UI, read when a file is picked.
#[derive(Clone, Debug)]
pub struct FirmwareSummary {
    pub path: PathBuf,
    pub name: String,
    pub kind: &'static str,
    pub total_bytes: usize,
    /// (address, length); empty for raw binaries.
    pub sections: Vec<(u32, usize)>,
}

impl FirmwareSummary {
    pub fn is_binary(&self) -> bool {
        self.sections.is_empty()
    }
}

pub fn summarize_firmware(path: &Path) -> Result<FirmwareSummary> {
    let fw =
        read_firmware_from_file(path).with_context(|| format!("cannot read {}", path.display()))?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let (kind, total_bytes, sections) = match &fw {
        Firmware::Binary(data) => ("Raw binary", data.len(), vec![]),
        Firmware::Sections(s) => {
            let kind = match ext.as_str() {
                "hex" | "ihex" | "ihx" => "Intel HEX",
                _ => "ELF",
            };
            (
                kind,
                s.iter().map(|s| s.data.len()).sum(),
                s.iter().map(|s| (s.address, s.data.len())).collect(),
            )
        }
    };
    Ok(FirmwareSummary {
        path: path.to_path_buf(),
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        kind,
        total_bytes,
        sections,
    })
}

fn flash(conn: Conn, opts: FlashOptions) -> Result<String> {
    step(tr("Reading firmware"), 0.02);
    let fw = read_firmware_from_file(&opts.path)
        .with_context(|| format!("cannot read {}", opts.path.display()))?;

    step(tr("Attaching target"), 0.05);
    let mut sess = attach(&conn)?;
    let keep_attached = opts.run && opts.sdi_print;
    let res = flash_in_session(&mut sess, fw, &opts);
    finish_session(&mut sess, !keep_attached, res)
}

fn flash_in_session(sess: &mut ProbeSession, fw: Firmware, opts: &FlashOptions) -> Result<String> {
    sess.dump_info()?;

    // Progress budget: erase 10 %, write 70 % (by bytes), verify 10 %, reset.
    let mut done = 0.08_f32;
    if opts.erase {
        step(tr("Erasing flash"), done);
        sess.erase_flash()?;
        done += 0.1;
    }

    let chunks: Vec<(u32, Vec<u8>)> = match fw {
        Firmware::Binary(data) => {
            let addr = opts
                .address
                .unwrap_or_else(|| sess.chip_family.code_flash_start());
            vec![(addr, data)]
        }
        Firmware::Sections(sections) => sections
            .into_iter()
            .map(|s| (sess.chip_family.fix_code_flash_start(s.address), s.data))
            .collect(),
    };
    let total: usize = chunks.iter().map(|(_, d)| d.len()).sum::<usize>().max(1);
    let write_budget = if opts.verify { 0.62 } else { 0.78 } - if opts.erase { 0.1 } else { 0.0 };
    let n = chunks.len();

    for (i, (addr, data)) in chunks.iter().enumerate() {
        let label = if n > 1 {
            tf(
                "Writing section {}/{} · {} at {}",
                &[
                    &(i + 1),
                    &n,
                    &human_bytes(data.len()),
                    &format!("0x{addr:08x}"),
                ],
            )
        } else {
            tf(
                "Writing {} at {}",
                &[&human_bytes(data.len()), &format!("0x{addr:08x}")],
            )
        };
        step(&label, done);
        log::info!(target: "tuxwlink", "Flashing {} bytes to 0x{:08x}", data.len(), addr);
        sess.write_flash(data, *addr)?;
        done += write_budget * data.len() as f32 / total as f32;
    }
    log::info!(target: "tuxwlink", "Flash done");
    thread::sleep(Duration::from_millis(300));

    if opts.verify {
        for (i, (addr, data)) in chunks.iter().enumerate() {
            step(&tf("Verifying {}/{}", &[&(i + 1), &n]), done);
            let read = sess.read_memory(*addr, data.len() as u32)?;
            if let Some(pos) = read.iter().zip(data.iter()).position(|(a, b)| a != b) {
                bail!(
                    "{}",
                    tf(
                        "Verification failed at {}: wrote {}, read {}",
                        &[
                            &format!("0x{:08x}", *addr as usize + pos),
                            &format!("0x{:02x}", data[pos]),
                            &format!("0x{:02x}", read[pos]),
                        ],
                    )
                );
            }
            done += 0.16 / n as f32;
        }
        log::info!(target: "tuxwlink", "Verify OK");
    }

    if opts.run {
        step(tr("Resetting target"), 0.95);
        sess.soft_reset()?;
        if opts.sdi_print {
            sess.set_sdi_print_enabled(true)?;
            log::info!(target: "tuxwlink", "{}", tr("SDI print enabled: open the WCH-Link serial port to read it"));
        }
        thread::sleep(Duration::from_millis(300));
    }

    Ok(tf("Flashed {} successfully", &[&human_bytes(total)]))
}

fn erase(conn: Conn, method: EraseMethod) -> Result<String> {
    match method {
        EraseMethod::Default => {
            step(tr("Attaching target"), 0.2);
            let mut sess = attach(&conn)?;
            step(tr("Erasing flash"), 0.5);
            let res = sess.erase_flash().map_err(Into::into);
            finish_session(&mut sess, true, res)?;
        }
        EraseMethod::PowerOff | EraseMethod::PinRst => {
            let chip = conn.chip.ok_or_else(|| {
                anyhow!(
                    "{}",
                    tr("Choose the chip family (or detect it) before a special erase")
                )
            })?;
            step(tr("Opening probe"), 0.2);
            let mut probe = WchLink::open_nth(selector_of(&conn.selector)?)?;
            step(tr("Erasing flash"), 0.5);
            if method == EraseMethod::PowerOff {
                ProbeSession::erase_flash_by_power_off(&mut probe, chip)?;
            } else {
                ProbeSession::erase_flash_by_rst_pin(&mut probe, chip)?;
            }
        }
    }
    Ok(tr("Flash erased").into())
}

pub fn human_bytes(n: usize) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MiB", n as f64 / (1024.0 * 1024.0))
    } else if n >= 1024 {
        format!("{:.1} KiB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

/// Error text with Linux-specific hints where they help.
/// Turns wlink / USB errors into a sentence a user can act on. The raw error
/// is kept in the log at debug level (visible with Verbose on).
fn friendly_error(err: &anyhow::Error) -> String {
    let text = format!("{err:#}");
    let friendly = err
        .chain()
        .find_map(|e| e.downcast_ref::<wlink::Error>())
        .and_then(describe_wlink_error)
        .or_else(|| {
            let lower = text.to_lowercase();
            if lower.contains("permission denied") || lower.contains("access denied") {
                Some(no_permission().into())
            } else if lower.contains("busy") && lower.contains("usb") {
                Some(
                    tr("The probe is in use by another program (openocd, wlink …). Close it and try again.")
                        .into(),
                )
            } else {
                None
            }
        });
    match friendly {
        Some(message) => {
            log::debug!(target: "tuxwlink", "{}", text.split_whitespace().collect::<Vec<_>>().join(" "));
            message
        }
        None => text,
    }
}

fn no_permission() -> &'static str {
    tr(
        "No permission to open the probe's USB device. Install the udev rules (Install Rules… in the banner or the Probe menu) and try again.",
    )
}

fn no_chip() -> &'static str {
    tr(
        "The chip does not respond. Check that it is powered and wired to the probe (SWDIO, SWCLK, GND — or SDI for CH32V003), and that its debug interface is enabled.",
    )
}

fn describe_wlink_error(e: &wlink::Error) -> Option<String> {
    use wlink::Error as E;
    Some(match e {
        // 0x55 is the probe's "attach failed" reply: nothing answered on SWD/SDI.
        E::Protocol(0x55, _) | E::NotAttached => no_chip().into(),
        E::Protocol(code, _) => {
            tf("The probe rejected the command (code {}). Replug the probe and try again.", &[&format!("0x{code:02x}")])
        }
        E::ProbeNotFound => tr("No WCH-Link found. Check the USB cable.").into(),
        E::ProbeModeNotSupported => {
            tr("The probe is in DAP mode. Switch it to RV mode in the Probe menu.").into()
        }
        E::UnsupportedChip(chip) => {
            tf("This WCH-Link model cannot program {}. A WCH-LinkE is needed.", &[&format!("{chip:?}")])
        }
        E::UnknownChip(id) => tf(
            "Unknown chip family ({}). Pick the chip family manually from the chip menu.",
            &[&format!("0x{id:02x}")],
        ),
        E::ChipMismatch(expected, found) => tf(
            "{} is selected but a {} is connected. Choose Auto-detect or {}.",
            &[&format!("{expected:?}"), &format!("{found:?}"), &format!("{found:?}")],
        ),
        E::Timeout => tr("The probe stopped responding. Replug it and try again.").into(),
        E::Busy | E::DmiFailed | E::AbstractCommandError(_) => {
            tr("The chip's debug module did not respond. Reset the chip or power-cycle it and try again.")
                .into()
        }
        E::InvalidPayload | E::InvalidPayloadLength => {
            tr("The probe sent an unexpected reply. Replug it and try again.").into()
        }
        E::Usb(u) => {
            let t = u.to_string().to_lowercase();
            if t.contains("permission denied") || t.contains("access denied") {
                no_permission().into()
            } else {
                tf("USB communication with the probe failed ({}). Replug it and try again.", &[u])
            }
        }
        _ => return None,
    })
}

const PID_RV: u16 = 0x8010;
const PID_DAP: u16 = 0x8012;

/// udev rules granting the logged-in user access to both probe modes.
pub const UDEV_RULES: &str = include_str!("../packaging/50-wch-link.rules");
pub const UDEV_RULES_PATH: &str = "/etc/udev/rules.d/50-wch-link.rules";

/// Shell command equivalent to the "Install Rules" button, for copying.
pub fn udev_install_command() -> String {
    format!(
        "sudo tee {UDEV_RULES_PATH} >/dev/null <<'EOF'\n{}EOF\n\
         sudo udevadm control --reload && sudo udevadm trigger --subsystem-match=usb --attr-match=idVendor=1a86",
        UDEV_RULES
    )
}

/// (product id, serial) of attached WCH-Links whose usbfs node the current
/// user cannot open read-write. Opening the node without claiming an
/// interface does not disturb the device.
fn inaccessible_probes() -> Vec<(u16, Option<String>)> {
    use nusb::MaybeFuture as _;
    let Ok(devices) = nusb::list_devices().wait() else {
        return vec![];
    };
    devices
        .filter(|d| d.vendor_id() == wlink::probe::VENDOR_ID)
        .filter(|d| matches!(d.product_id(), PID_RV | PID_DAP))
        .filter(|d| {
            let node = format!("/dev/bus/usb/{:03}/{:03}", d.busnum(), d.device_address());
            matches!(
                std::fs::OpenOptions::new().read(true).write(true).open(&node),
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied
            )
        })
        .map(|d| (d.product_id(), d.serial_number().map(str::to_string)))
        .collect()
}

fn lacks_access(blocked: &[(u16, Option<String>)], mode: ProbeMode, selector: &str) -> bool {
    let pid = if mode == ProbeMode::Rv {
        PID_RV
    } else {
        PID_DAP
    };
    // Selectors are `VID:PID:SERIAL` when a serial is known, else an index.
    let serial = selector
        .rsplit(':')
        .next()
        .filter(|_| selector.contains(':'));
    blocked.iter().any(|(p, s)| {
        *p == pid
            && match (serial, s) {
                (Some(want), Some(have)) => want.eq_ignore_ascii_case(have),
                _ => true,
            }
    })
}

fn no_access_message(mode: ProbeMode) -> String {
    let pid = if mode == ProbeMode::Rv {
        PID_RV
    } else {
        PID_DAP
    };
    tf(
        "No permission for USB device 1a86:{} — udev rule missing",
        &[&format!("{pid:04x}")],
    )
}

/// Writes the rules with pkexec (polkit asks for the password), then reloads
/// udev so the attached probe gets the new permissions without a replug.
fn install_udev_rules() -> Result<()> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    let script = format!(
        "cat > {UDEV_RULES_PATH} && chmod 644 {UDEV_RULES_PATH} && udevadm control --reload \
         && udevadm trigger --subsystem-match=usb --attr-match=idVendor=1a86 && udevadm settle"
    );
    let mut child = Command::new("pkexec")
        .args(["/bin/sh", "-c", &script])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("cannot run pkexec (is polkit installed?)")?;
    child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(UDEV_RULES.as_bytes())?;
    let out = child.wait_with_output()?;
    match out.status.code() {
        Some(0) => {
            log::info!(target: "tuxwlink", "Installed {UDEV_RULES_PATH}");
            Ok(())
        }
        Some(126) | Some(127) => bail!("{}", tr("Authorisation was cancelled or refused")),
        _ => bail!(
            "{}",
            tf(
                "Installing udev rules failed: {}",
                &[&String::from_utf8_lossy(&out.stderr).trim()]
            )
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_blocked_probes_by_mode_and_serial() {
        let blocked = vec![(PID_DAP, Some("BEEC8F0643C2".to_string()))];
        assert!(lacks_access(
            &blocked,
            ProbeMode::Dap,
            "1a86:8012:beec8f0643c2"
        ));
        assert!(!lacks_access(&blocked, ProbeMode::Dap, "1a86:8012:OTHER"));
        assert!(!lacks_access(
            &blocked,
            ProbeMode::Rv,
            "1a86:8010:BEEC8F0643C2"
        ));
        // Index selectors cannot be matched exactly: assume the worst.
        assert!(lacks_access(&blocked, ProbeMode::Dap, "0"));
        assert!(!lacks_access(&[], ProbeMode::Dap, "0"));
    }

    #[test]
    fn explains_attach_failure() {
        let err = anyhow::Error::from(wlink::Error::Protocol(0x55, vec![0x81, 0x55, 1, 1]));
        assert_eq!(friendly_error(&err), no_chip());
        let err = anyhow::Error::from(wlink::Error::Custom("other".into()));
        assert_eq!(friendly_error(&err), "other");
    }

    #[test]
    fn rules_cover_both_modes() {
        assert!(UDEV_RULES.contains("\"8010\""));
        assert!(UDEV_RULES.contains("\"8012\""));
    }
}
