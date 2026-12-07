//! Blocking wlink operations, run one at a time on a background thread.
//!
//! Every job reports through [`crate::events`]: progress steps while it runs,
//! then exactly one `Finished`. wlink's own `log` output reaches the UI console
//! through the logger.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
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
    events::{AppEvent, AutoEvent, AutoOutcome, emit},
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
    /// Enable read protection after writing (and verifying).
    pub protect: bool,
}

/// Settings of automatic (production) flashing: every chip that is
/// connected to the probe gets flashed once.
#[derive(Clone, Debug)]
pub struct AutoOptions {
    pub flash: FlashOptions,
    /// How long a chip must keep answering before it is flashed (contact
    /// bounce when it is pressed into a fixture).
    pub settle: Duration,
    /// Chips that are already read-protected: erase and flash them (on) or
    /// leave them alone (off).
    pub erase_protected: bool,
    /// CSV file every chip is recorded in.
    pub report: Option<PathBuf>,
    /// Flash only chips of the same model as the first one of the run.
    pub same_chip: bool,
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
    /// Install the udev rule for both probe modes through pkexec.
    InstallUdevRules,
    /// Delete the program's udev rule through pkexec.
    RemoveUdevRules,
    /// Flash every chip that gets connected, until `stop` is set.
    Auto(Conn, AutoOptions, Arc<AtomicBool>),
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
                let name = match &info.chip_name {
                    Some(name) => format!("{name} ({:?})", info.family),
                    None => format!("{:?}", info.family),
                };
                let mut details = vec![format!("ID 0x{:08x}", info.chip_id)];
                details.extend(info.flash_kb.map(|kb| format!("{kb} KiB")));
                details.extend(info.uid.as_ref().map(|uid| format!("UID {uid}")));
                if let Some(protected) = info.read_protected {
                    details.push(
                        if protected {
                            tr("read protection on")
                        } else {
                            tr("read protection off")
                        }
                        .to_string(),
                    );
                }
                let msg = tf("Detected {}: {}", &[&name, &details.join(", ")]);
                emit(AppEvent::Target(info));
                msg
            })
        }
        Job::Flash(conn, opts) => flash(conn, opts),
        Job::Auto(conn, opts, stop) => auto(conn, opts, stop),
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
            emit(AppEvent::Protection(protect));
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
        Job::InstallUdevRules | Job::RemoveUdevRules => {
            let remove = matches!(job, Job::RemoveUdevRules);
            step(tr("Waiting for authorisation"), 0.3);
            let result = if remove {
                crate::udev::remove()
            } else {
                crate::udev::install()
            };
            if let Err(e) = result {
                // Anything but a cancelled password dialog: the commands to
                // do it by hand are offered.
                if e != crate::udev::RootError::Cancelled {
                    emit(AppEvent::RootFailed {
                        remove,
                        error: e.message(),
                    });
                }
                bail!("{}", e.message());
            }
            log::info!(
                target: "tuxwlink",
                "{}",
                if remove {
                    tf("Removed {}", &[&crate::udev::RULE_FILE])
                } else {
                    tf("Installed {}", &[&crate::udev::RULE_FILE])
                }
            );
            step(tr("Re-reading probes"), 0.8);
            thread::sleep(Duration::from_millis(800));
            emit(AppEvent::Probes(scan()?));
            Ok(if remove {
                tr("udev rule removed").into()
            } else {
                tr("udev rules installed").into()
            })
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
        "{}",
        tf(
            "USB scan: WCH-Link devices found: {} (1a86:{} RV, 1a86:{} DAP)",
            &[
                &choices.len(),
                &format!("{PID_RV:04x}"),
                &format!("{PID_DAP:04x}")
            ]
        )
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
        let mode = format!("{:?}", choice.mode).to_uppercase();
        log::debug!(
            target: "tuxwlink",
            "{}",
            if entry.no_access {
                tf(
                    "{}: {} mode, selector {}, no access",
                    &[&entry.label, &mode, &choice.selector],
                )
            } else {
                tf(
                    "{}: {} mode, selector {}",
                    &[&entry.label, &mode, &choice.selector],
                )
            }
        );
        if entry.no_access {
            entry.error = Some(no_access_message(choice.mode));
        } else if choice.mode == ProbeMode::Rv {
            match selector_of(&choice.selector).and_then(|s| Ok(WchLink::open_nth(s)?)) {
                Ok(probe) => {
                    let info = probe.info;
                    let (major, minor) = info.display_version();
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
                log::warn!(target: "tuxwlink", "{}", tf("Detach also failed: {}", &[&e]));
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
        read_firmware_from_file(path).with_context(|| tf("Cannot read {}", &[&path.display()]))?;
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
        .with_context(|| tf("Cannot read {}", &[&opts.path.display()]))?;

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
        emit(AppEvent::Protection(false));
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
        log::info!(
            target: "tuxwlink",
            "{}",
            tf("Writing {} bytes at {}", &[&data.len(), &format!("0x{addr:08x}")])
        );
        sess.write_flash(data, *addr)?;
        done += write_budget * data.len() as f32 / total as f32;
    }
    log::info!(target: "tuxwlink", "{}", tr("Writing done"));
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
        log::info!(target: "tuxwlink", "{}", tr("Verification passed"));
    }

    if opts.protect {
        if !sess.chip_family.support_flash_protect() {
            bail!(
                "{}",
                tf(
                    "{} does not support flash protection",
                    &[&format!("{:?}", sess.chip_family)]
                )
            );
        }
        step(tr("Protecting flash"), 0.9);
        sess.protect_flash()?;
        emit(AppEvent::Protection(true));
    }

    if opts.run {
        step(tr("Resetting target"), 0.95);
        match sess.soft_reset() {
            Ok(()) => {}
            // A protected chip may refuse debug access until it is powered
            // again; it is flashed and protected all the same.
            Err(e) if opts.protect => log::warn!(
                target: "tuxwlink",
                "{}",
                tf("Reset after protection failed ({}): power the chip again to start it", &[&e])
            ),
            Err(e) => return Err(e.into()),
        }
        if opts.sdi_print {
            sess.set_sdi_print_enabled(true)?;
            log::info!(target: "tuxwlink", "{}", tr("SDI print enabled: open the WCH-Link serial port to read it"));
        }
        thread::sleep(Duration::from_millis(300));
    }

    Ok(if opts.protect {
        tf("Flashed {} and protected", &[&human_bytes(total)])
    } else {
        tf("Flashed {} successfully", &[&human_bytes(total)])
    })
}

// ---------------------------------------------------------------------------
// Automatic flashing

/// Polling interval of the "is a chip connected?" check.
const AUTO_POLL: Duration = Duration::from_millis(250);
/// A chip counts as removed after this many polls without an answer.
const AUTO_GONE_POLLS: u32 = 3;

/// Waits for a chip, flashes it, waits until it is removed, and again, until
/// `stop` is set. The probe stays open the whole time; a chip that stays
/// connected is never flashed twice.
fn auto(conn: Conn, opts: AutoOptions, stop: Arc<AtomicBool>) -> Result<String> {
    step(tr("Reading firmware"), 0.0);
    let fw = read_firmware_from_file(&opts.flash.path)
        .with_context(|| tf("Cannot read {}", &[&opts.flash.path.display()]))?;
    let crc = format!("{:08X}", crc32(&std::fs::read(&opts.flash.path)?));
    let fw_name = opts
        .flash
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Not with the SDI console: the next chip needs the probe.
    let flash_opts = FlashOptions {
        sdi_print: false,
        ..opts.flash.clone()
    };
    let mut report = opts.report.as_deref().and_then(|path| match Report::open(path) {
        Ok(r) => {
            log::info!(target: "tuxwlink", "{}", tf("Report: {}", &[&path.display()]));
            Some(r)
        }
        Err(e) => {
            log::warn!(target: "tuxwlink", "{}", tf("Cannot write the report {}: {}", &[&path.display(), &e]));
            None
        }
    });
    log::info!(
        target: "tuxwlink",
        "{}",
        tf("Auto flashing {} (CRC32 {}): connect a chip", &[&fw_name, &crc])
    );

    let mut probe = None;
    let (mut ok, mut failed, mut skipped) = (0u32, 0u32, 0u32);
    // Model of the first flashed chip, when the run is limited to one model.
    let mut batch: Option<String> = None;
    'run: loop {
        emit(AppEvent::Auto(AutoEvent::Waiting));
        step(tr("Waiting for a chip…"), 0.0);
        // A chip has to answer for `settle` without a break.
        let mut since: Option<Instant> = None;
        loop {
            if stop.load(Ordering::Relaxed) {
                break 'run;
            }
            if chip_present(open(&mut probe, &conn)?, &conn)? {
                if since.get_or_insert_with(Instant::now).elapsed() >= opts.settle {
                    break;
                }
            } else {
                since = None;
            }
            thread::sleep(AUTO_POLL);
        }

        emit(AppEvent::Auto(AutoEvent::Flashing));
        let result = flash_connected(
            &mut probe,
            &conn,
            &fw,
            &flash_opts,
            opts.erase_protected,
            batch.as_deref(),
        );
        if opts.same_chip && batch.is_none() && result.outcome == AutoOutcome::Ok {
            log::info!(
                target: "tuxwlink",
                "{}",
                tf("Batch: {}. Chips of another model will not be flashed", &[&result.model])
            );
            emit(AppEvent::Auto(AutoEvent::Batch(result.model.clone())));
            batch = Some(result.model.clone());
        }
        match result.outcome {
            AutoOutcome::Ok => ok += 1,
            AutoOutcome::Failed => failed += 1,
            AutoOutcome::Skipped => skipped += 1,
        }
        let who = match &result.uid {
            Some(uid) => format!("{} {uid}", result.chip),
            None => result.chip.clone(),
        };
        let line = format!("{who}: {}", result.message);
        match result.outcome {
            AutoOutcome::Ok => log::info!(target: "tuxwlink", "{line}"),
            AutoOutcome::Skipped => log::warn!(target: "tuxwlink", "{line}"),
            AutoOutcome::Failed => log::error!(target: "tuxwlink", "{line}"),
        }
        if let Some(r) = &mut report
            && let Err(e) = r.row(&result, &fw_name, &crc)
        {
            log::warn!(target: "tuxwlink", "{}", tf("Cannot write the report {}: {}", &[&"CSV", &e]));
        }
        step(
            match result.outcome {
                AutoOutcome::Ok => tr("Done — replace the chip"),
                AutoOutcome::Skipped => tr("Skipped — replace the chip"),
                AutoOutcome::Failed => tr("Failed — replace the chip"),
            },
            if result.outcome == AutoOutcome::Ok {
                1.0
            } else {
                0.0
            },
        );
        emit(AppEvent::Auto(AutoEvent::Done {
            outcome: result.outcome,
            message: format!("{}: {}", result.chip, result.message),
        }));

        // Wait until the chip is gone: the one in the fixture is done.
        let mut misses = 0;
        while misses < AUTO_GONE_POLLS {
            if stop.load(Ordering::Relaxed) {
                break 'run;
            }
            if chip_present(open(&mut probe, &conn)?, &conn)? {
                misses = 0;
            } else {
                misses += 1;
            }
            thread::sleep(AUTO_POLL);
        }
    }
    Ok(tf(
        "Auto flashing stopped: {} flashed, {} failed, {} skipped",
        &[&ok, &failed, &skipped],
    ))
}

/// The probe of an automatic run, opened again after a failed attach (which
/// consumes it).
fn open<'a>(probe: &'a mut Option<WchLink>, conn: &Conn) -> Result<&'a mut WchLink> {
    if probe.is_none() {
        *probe = Some(WchLink::open_nth(selector_of(&conn.selector)?)?);
    }
    Ok(probe.as_mut().expect("opened above"))
}

/// One attach attempt, without wlink's retries and log lines: does a chip
/// answer on SWD/SDI? USB errors (probe unplugged) end the run.
fn chip_present(probe: &mut WchLink, conn: &Conn) -> Result<bool> {
    let chip = conn.chip.unwrap_or(RiscvChip::CH32V103);
    probe.send_command(commands::SetSpeed {
        riscvchip: chip as u8,
        speed: conn.speed,
    })?;
    match probe.send_command(commands::control::AttachChip) {
        Ok(_) => {
            let _ = probe.send_command(commands::control::OptEnd);
            Ok(true)
        }
        Err(e @ (wlink::Error::Usb(_) | wlink::Error::ProbeNotFound)) => Err(e.into()),
        Err(_) => Ok(false),
    }
}

/// What happened to one chip of an automatic run.
struct ChipResult {
    outcome: AutoOutcome,
    /// Shown name: the model, or the family when the model is unknown.
    chip: String,
    /// What a batch is compared by (the same as `chip` once identified).
    model: String,
    uid: Option<String>,
    message: String,
}

/// Identifies and flashes the connected chip; always gives the probe back.
/// With `batch`, a chip of another model is not flashed.
fn flash_connected(
    probe: &mut Option<WchLink>,
    conn: &Conn,
    fw: &Firmware,
    opts: &FlashOptions,
    erase_protected: bool,
    batch: Option<&str>,
) -> ChipResult {
    let mut result = ChipResult {
        outcome: AutoOutcome::Failed,
        chip: tr("Unknown chip").to_string(),
        model: String::new(),
        uid: None,
        message: String::new(),
    };
    step(tr("Attaching target"), 0.02);
    let attached = match probe.take() {
        Some(p) => ProbeSession::attach(p, conn.chip, conn.speed).map_err(Into::into),
        None => Err(anyhow!("{}", tr("No usable WCH-Link in RV mode"))),
    };
    let mut sess = match attached {
        Ok(s) => s,
        Err(e) => {
            result.message = friendly_error(&e);
            return result;
        }
    };
    let res = (|| -> Result<(AutoOutcome, String)> {
        let info = detect(&mut sess)?;
        result.chip = info
            .chip_name
            .clone()
            .unwrap_or_else(|| format!("{:?}", info.family));
        result.model = result.chip.clone();
        result.uid = info.uid.clone();
        let protected = info.read_protected == Some(true);
        emit(AppEvent::Target(info));
        if let Some(batch) = batch
            && result.model != batch
        {
            return Ok((
                AutoOutcome::Failed,
                tf("not flashed: the batch is {}", &[&batch]),
            ));
        }
        let mut opts = opts.clone();
        if protected {
            if !erase_protected {
                return Ok((
                    AutoOutcome::Skipped,
                    tr("already protected, not flashed").into(),
                ));
            }
            // erase_flash removes the protection first (mass erase).
            opts.erase = true;
        }
        Ok((
            AutoOutcome::Ok,
            flash_in_session(&mut sess, fw.clone(), &opts)?,
        ))
    })();
    match finish_session(&mut sess, true, res) {
        Ok((outcome, message)) => {
            result.outcome = outcome;
            result.message = message;
        }
        Err(e) => result.message = friendly_error(&e),
    }
    *probe = Some(sess.probe);
    result
}

/// CSV record of an automatic run: one line per chip.
struct Report {
    file: std::fs::File,
}

impl Report {
    fn open(path: &Path) -> std::io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        if file.metadata()?.len() == 0 {
            writeln!(file, "time,result,chip,uid,firmware,crc32,message")?;
        }
        Ok(Report { file })
    }

    fn row(&mut self, r: &ChipResult, firmware: &str, crc: &str) -> std::io::Result<()> {
        let result = match r.outcome {
            AutoOutcome::Ok => "ok",
            AutoOutcome::Failed => "failed",
            AutoOutcome::Skipped => "skipped",
        };
        let time = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let fields = [
            time.as_str(),
            result,
            &r.chip,
            r.uid.as_deref().unwrap_or(""),
            firmware,
            crc,
            &r.message,
        ];
        let line: Vec<String> = fields.iter().map(|f| csv_field(f)).collect();
        writeln!(self.file, "{}", line.join(","))?;
        self.file.flush()
    }
}

/// Quotes a CSV field when it needs it.
fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

/// CRC-32 (IEEE), as `crc32` / zip print it: identifies the firmware file
/// in the report.
fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

fn erase(conn: Conn, method: EraseMethod) -> Result<String> {
    match method {
        EraseMethod::Default => {
            step(tr("Attaching target"), 0.2);
            let mut sess = attach(&conn)?;
            step(tr("Erasing flash"), 0.5);
            let res = sess.erase_flash().map_err(Into::into);
            finish_session(&mut sess, true, res)?;
            // Erasing a protected chip removes the protection first.
            emit(AppEvent::Protection(false));
        }
        EraseMethod::PowerOff | EraseMethod::PinRst => {
            let chip = conn
                .chip
                .ok_or_else(|| anyhow!("{}", tr("Detect the chip before a special erase")))?;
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
            "Unknown chip family ({}): this version of TuxWLink does not support it.",
            &[&format!("0x{id:02x}")],
        ),
        E::ChipMismatch(expected, found) => tf(
            "{} was expected, but a {} is connected.",
            &[&format!("{expected:?}"), &format!("{found:?}")],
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

use crate::udev::{PID_DAP, PID_RV};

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_the_standard() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn csv_fields_are_quoted_when_needed() {
        assert_eq!(csv_field("CH32V003"), "CH32V003");
        assert_eq!(csv_field("a, b"), "\"a, b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
    }

    /// Polls the connected probe for a chip, as automatic flashing does
    /// (attach and detach only, nothing is written):
    /// `cargo test chip_presence_report -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn chip_presence_report() {
        let probes = scan().unwrap();
        let p = probes
            .iter()
            .find(|p| p.mode == ProbeMode::Rv)
            .expect("no probe in RV mode");
        let conn = Conn {
            selector: p.selector.clone(),
            chip: None,
            speed: Speed::default(),
        };
        let mut probe = None;
        for i in 0..8 {
            let t = Instant::now();
            let present = chip_present(open(&mut probe, &conn).unwrap(), &conn).unwrap();
            println!("poll {i}: chip present = {present} ({:?})", t.elapsed());
            thread::sleep(AUTO_POLL);
        }
    }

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
}
