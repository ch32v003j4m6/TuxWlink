//! Main window: state, event handling and rendering.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures::{StreamExt as _, channel::mpsc::UnboundedReceiver};
use gpui::{
    AnyElement, App, ClickEvent, Context, CursorStyle, Decorations, Entity, ExternalPaths,
    FocusHandle, Focusable, FontWeight, HitboxBehavior, KeyBinding, MouseButton, PathPromptOptions,
    Pixels, Point, ResizeEdge, ScrollHandle, Size, Task, Window, actions, anchored, canvas,
    deferred, div, point, prelude::*, px,
};
use wlink::{
    commands::{Speed, control::SetPower},
    probe::ProbeMode,
};

use crate::{
    events::{AppEvent, AutoEvent, AutoOutcome, LogLine},
    i18n::{self, Lang, t as tr, tf},
    input::Entry,
    theme::{Theme, alpha},
    widgets::{
        Button, Row, Switch, any, boxed_list, icon, popover_shadow, progress_bar, tag, theme,
    },
    worker::{
        self, AutoOptions, Conn, EraseMethod, FirmwareSummary, FlashOptions, Job, ProbeEntry,
        TargetInfo,
    },
};

actions!(tuxwlink, [OpenFirmware, Refresh, FlashNow, Quit, Dismiss]);

pub fn bind_keys(cx: &mut App) {
    let ctx = Some("TuxWlink");
    cx.bind_keys([
        KeyBinding::new("ctrl-o", OpenFirmware, ctx),
        KeyBinding::new("f5", Refresh, ctx),
        KeyBinding::new("ctrl-r", Refresh, ctx),
        KeyBinding::new("ctrl-enter", FlashNow, ctx),
        KeyBinding::new("ctrl-q", Quit, ctx),
        KeyBinding::new("escape", Dismiss, ctx),
    ]);
}

const CSD_INSET: Pixels = px(12.0);
const WINDOW_RADIUS: Pixels = px(12.0);
const MAX_LOG_LINES: usize = 5000;

/// Families offered in the chip menu, in a human order.
const SPEEDS: &[(Speed, &str, &str)] = &[
    (Speed::High, "High", "6 MHz"),
    (Speed::Medium, "Medium", "4 MHz"),
    (Speed::Low, "Low", "400 kHz"),
];

const ERASE_METHODS: &[(EraseMethod, &str, &str)] = &[
    (
        EraseMethod::Default,
        "Debug interface",
        "Erase through SWD/SDI",
    ),
    (
        EraseMethod::PowerOff,
        "Power cycle",
        "Probe cuts target power first",
    ),
    (
        EraseMethod::PinRst,
        "RST pin",
        "Needs the nRST line connected",
    ),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum JobKind {
    /// Probe scan the user did not ask for (startup, hot-plug).
    SilentScan,
    Scan,
    Detect,
    Flash,
    Erase,
    Protect,
    Reset,
    Power {
        five_volt: bool,
        previous: bool,
    },
    ModeSwitch,
    InstallRules,
    RemoveRules,
    /// Automatic flashing: runs until stopped.
    Auto,
}

/// Connect delays offered for automatic flashing, in milliseconds.
const SETTLE_CHOICES: [u64; 4] = [200, 500, 1000, 2000];

/// A running automatic flashing session.
struct AutoRun {
    stop: Arc<AtomicBool>,
    phase: AutoPhase,
    ok: u32,
    failed: u32,
    skipped: u32,
    /// Model every chip of the run must be (the first flashed one).
    batch: Option<String>,
}

#[derive(Clone, PartialEq)]
enum AutoPhase {
    Waiting,
    Flashing,
    /// The chip is done; waiting for it to be removed.
    Done(AutoOutcome, String),
}

struct Busy {
    kind: JobKind,
    label: String,
    fraction: f32,
}

type MenuAction = Box<dyn Fn(&mut TuxWlink, &mut Context<TuxWlink>)>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Menu {
    /// Flash options popover (gear next to the Flash button).
    FlashOptions,
    Probe,
    Speed,
    Main,
    /// Interface language (button at the left of the header bar).
    Language,
    /// Firmware files opened lately (button next to Open).
    Recent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Confirm {
    /// Delete the program's udev rule (main menu).
    RemoveRules,
    Erase,
    Protect,
    Unprotect,
    ModeSwitch {
        to_dap: bool,
    },
}

enum Dialog {
    Confirm(Confirm),
    About,
    /// No udev rule gives access to these probe modes (product ids).
    UdevOffer(Vec<u16>),
    /// Installing or removing the rule through pkexec failed.
    RootFailed {
        remove: bool,
        error: String,
    },
}

/// Drag payload for a log scrollbar thumb (gpui drag type).
struct ScrollbarDrag;

/// Where a thumb drag started: pointer y and the log's vertical offset.
#[derive(Clone, Copy)]
struct ThumbDrag {
    start_mouse: Pixels,
    start_offset: Pixels,
}

/// Overlay scrollbar metrics: (thumb top, thumb height) in pixels from the
/// top of the track. `None` when nothing scrolls.
fn thumb_geometry(viewport: f32, max_offset: f32, offset: f32) -> Option<(f32, f32)> {
    if max_offset <= 0.5 || viewport <= 0. {
        return None;
    }
    let track = viewport - 4.;
    let len = (track * viewport / (viewport + max_offset)).clamp(24_f32.min(track), track);
    let start = (-offset / max_offset).clamp(0., 1.) * (track - len);
    Some((start + 2., len))
}

pub struct TuxWlink {
    focus: FocusHandle,
    probes: Vec<ProbeEntry>,
    probe_ix: usize,
    /// `None` = auto-detect.
    speed: Speed,
    target: Option<TargetInfo>,
    firmware: Option<FirmwareSummary>,
    /// Firmware files opened lately, the newest first.
    recent: Vec<PathBuf>,
    address: Entity<Entry>,
    erase_before: bool,
    verify: bool,
    run_after: bool,
    sdi_print: bool,
    /// Read protection after flashing (manual and automatic).
    protect_after: bool,
    /// Automatic flashing: a chip must answer this long before it is flashed.
    auto_settle_ms: u64,
    /// Automatic flashing: erase and flash chips that are already protected.
    auto_erase_protected: bool,
    auto_sound: bool,
    auto_report: bool,
    auto_same_chip: bool,
    auto: Option<AutoRun>,
    erase_method: EraseMethod,
    power_3v3: bool,
    power_5v: bool,
    busy: Option<Busy>,
    last_flash: Option<(bool, String)>,
    logs: Vec<LogLine>,
    verbose: bool,
    log_scroll: ScrollHandle,
    /// Pointer is over the log: show its scrollbars.
    log_hovered: bool,
    /// Scrollbar thumb being dragged in the log.
    log_drag: Option<ThumbDrag>,
    menu: Option<(Menu, Point<Pixels>)>,
    dialog: Option<Dialog>,
    /// The udev rule was offered (or installed / removed) in this session:
    /// no more offers, the banner and the menus remain.
    udev_asked: bool,
    _tasks: Vec<Task<()>>,
}

impl TuxWlink {
    pub fn new(
        events: UnboundedReceiver<AppEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let address = cx.new(|cx| {
            Entry::new(cx, "0x08000000", |c| {
                c.is_ascii_hexdigit() || c == 'x' || c == 'X'
            })
        });

        // Follow the desktop light/dark preference.
        cx.observe_window_appearance(window, |_, window, cx| {
            let t = theme(cx);
            let next =
                Theme::for_appearance(appearance(window), t.font.clone(), t.mono_font.clone());
            cx.set_global(next);
            window.refresh();
        })
        .detach();

        let pump = cx.spawn(async move |this, cx| {
            let mut events = events;
            while let Some(event) = events.next().await {
                if this
                    .update(cx, |this, cx| this.handle_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        // Hot-plug: cheaply re-list probes while idle and rescan on change.
        let hotplug = cx.spawn(async move |this, cx| {
            let mut last: Option<Vec<String>> = None;
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let Ok(idle) = this.update(cx, |this, _| this.busy.is_none()) else {
                    break;
                };
                if !idle {
                    continue;
                }
                let now = cx
                    .background_executor()
                    .spawn(async {
                        wlink::probe::WchLink::probe_choices()
                            .map(|c| {
                                c.into_iter()
                                    .map(|c| format!("{}{:?}", c.selector, c.mode))
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default()
                    })
                    .await;
                if last.as_ref().is_some_and(|l| *l != now) {
                    let _ = this.update(cx, |this, cx| {
                        this.start(Job::Scan, JobKind::SilentScan, tr("Scanning probes"), cx)
                    });
                }
                last = Some(now);
            }
        });

        let settings = crate::state::settings();
        let flag =
            |key: &str, default: bool| settings.get(key).map(|v| v == "true").unwrap_or(default);
        let mut this = Self {
            focus: cx.focus_handle(),
            probes: vec![],
            probe_ix: 0,
            speed: Speed::High,
            target: None,
            firmware: None,
            recent: crate::state::recent_firmware(),
            address,
            erase_before: flag("erase_before", false),
            verify: flag("verify", false),
            run_after: flag("run_after", true),
            sdi_print: false,
            protect_after: flag("protect_after", false),
            auto_settle_ms: settings
                .get("auto_settle_ms")
                .and_then(|v| v.parse().ok())
                .filter(|v| SETTLE_CHOICES.contains(v))
                .unwrap_or(500),
            auto_erase_protected: flag("auto_erase_protected", false),
            auto_sound: flag("auto_sound", true),
            auto_report: flag("auto_report", true),
            auto_same_chip: flag("auto_same_chip", true),
            auto: None,
            erase_method: EraseMethod::Default,
            power_3v3: false,
            power_5v: false,
            busy: None,
            last_flash: None,
            logs: vec![],
            verbose: false,
            log_scroll: ScrollHandle::new(),
            log_hovered: false,
            log_drag: None,
            menu: None,
            udev_asked: false,
            dialog: None,
            _tasks: vec![pump, hotplug],
        };
        this.start(Job::Scan, JobKind::SilentScan, tr("Scanning probes"), cx);
        window.focus(&this.focus);
        this.check_udev();
        this
    }

    // -- USB access (udev) -------------------------------------------------

    /// At start: offers the rule when no installed rule gives access to a
    /// probe mode.
    fn check_udev(&mut self) {
        if crate::udev::is_root() {
            return;
        }
        let missing = crate::udev::uncovered();
        if !missing.is_empty() {
            log::info!(
                target: "tuxwlink",
                "{}",
                tf("No udev rule gives access to: {}", &[&missing
                    .iter()
                    .map(|&p| crate::udev::describe(p))
                    .collect::<Vec<_>>()
                    .join(", ")])
            );
            self.offer_udev(missing);
        }
    }

    fn offer_udev(&mut self, missing: Vec<u16>) {
        if self.udev_asked || self.dialog.is_some() {
            return;
        }
        self.udev_asked = true;
        self.dialog = Some(Dialog::UdevOffer(missing));
    }

    fn install_udev(&mut self, cx: &mut Context<Self>) {
        self.udev_asked = true;
        self.start(
            Job::InstallUdevRules,
            JobKind::InstallRules,
            tr("Installing udev rules"),
            cx,
        );
    }

    fn remove_udev(&mut self, cx: &mut Context<Self>) {
        // Removed on purpose: no offer to install it again.
        self.udev_asked = true;
        self.start(
            Job::RemoveUdevRules,
            JobKind::RemoveRules,
            tr("Removing the udev rule"),
            cx,
        );
    }

    // -- state helpers -----------------------------------------------------

    fn probe(&self) -> Option<&ProbeEntry> {
        self.probes.get(self.probe_ix)
    }

    fn rv_probe(&self) -> Option<&ProbeEntry> {
        self.probe()
            .filter(|p| p.mode == ProbeMode::Rv && p.error.is_none())
    }

    fn conn(&self) -> Option<Conn> {
        self.rv_probe().map(|p| Conn {
            selector: p.selector.clone(),
            chip: None,
            speed: self.speed,
        })
    }

    fn is_busy(&self) -> bool {
        self.busy.is_some()
    }

    fn start(&mut self, job: Job, kind: JobKind, label: &str, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(Busy {
            kind,
            label: label.to_string(),
            fraction: 0.0,
        });
        if kind == JobKind::Flash {
            self.last_flash = None;
        }
        worker::spawn(job);
        cx.notify();
    }

    fn handle_event(&mut self, event: AppEvent, cx: &mut Context<Self>) {
        match event {
            AppEvent::Log(line) => {
                self.logs.push(line);
                if self.logs.len() > MAX_LOG_LINES {
                    self.logs.drain(..self.logs.len() - MAX_LOG_LINES);
                }
                // Vertical only: keep the horizontal position.
                self.log_scroll.scroll_to_bottom();
            }
            AppEvent::Probes(probes) => {
                let previous = self.probe().map(|p| p.selector.clone());
                self.probes = probes;
                self.probe_ix = previous
                    .as_ref()
                    .and_then(|sel| self.probes.iter().position(|p| &p.selector == sel))
                    .or_else(|| self.probes.iter().position(|p| p.mode == ProbeMode::Rv))
                    .unwrap_or(0);
                // A detected chip belongs to the probe it was read through:
                // forget it when that probe goes away, changes or leaves RV mode.
                let current = self.rv_probe().map(|p| p.selector.clone());
                if current.is_none() || current != previous {
                    self.target = None;
                }
                // A probe was plugged in that this user may not open.
                let mut denied: Vec<u16> = self
                    .probes
                    .iter()
                    .filter(|p| p.no_access)
                    .map(|p| {
                        if p.mode == ProbeMode::Dap {
                            crate::udev::PID_DAP
                        } else {
                            crate::udev::PID_RV
                        }
                    })
                    .collect();
                denied.dedup();
                if !denied.is_empty() && !self.is_busy() {
                    self.offer_udev(denied);
                }
            }
            AppEvent::Target(info) => self.target = Some(info),
            AppEvent::Protection(protected) => {
                if let Some(target) = &mut self.target
                    && target.read_protected.is_some()
                {
                    target.read_protected = Some(protected);
                }
            }
            AppEvent::Progress { label, fraction } => {
                if let Some(busy) = &mut self.busy {
                    busy.label = label;
                    busy.fraction = fraction;
                }
            }
            AppEvent::Auto(event) => {
                if let Some(run) = &mut self.auto {
                    run.phase = match event {
                        AutoEvent::Waiting => AutoPhase::Waiting,
                        AutoEvent::Flashing => AutoPhase::Flashing,
                        AutoEvent::Batch(model) => {
                            run.batch = Some(model);
                            run.phase.clone()
                        }
                        AutoEvent::Done { outcome, message } => {
                            match outcome {
                                AutoOutcome::Ok => run.ok += 1,
                                AutoOutcome::Failed => run.failed += 1,
                                AutoOutcome::Skipped => run.skipped += 1,
                            }
                            if self.auto_sound {
                                Self::play_sound(outcome == AutoOutcome::Ok);
                            }
                            AutoPhase::Done(outcome, message)
                        }
                    };
                }
            }
            AppEvent::RootFailed { remove, error } => {
                self.dialog = Some(Dialog::RootFailed { remove, error });
            }
            AppEvent::Finished { ok, message, .. } => {
                let kind = self.busy.take().map(|b| b.kind);
                // Failures are already in the log (the worker writes them);
                // record successes there too.
                if ok && kind != Some(JobKind::SilentScan) {
                    log::info!(target: "tuxwlink", "{message}");
                }
                match kind {
                    Some(JobKind::Power {
                        five_volt,
                        previous,
                    }) if !ok => {
                        if five_volt {
                            self.power_5v = previous;
                        } else {
                            self.power_3v3 = previous;
                        }
                    }
                    // The chip is gone or unreadable: block maintenance again.
                    Some(JobKind::Detect) if !ok => self.target = None,
                    Some(JobKind::Flash) => self.last_flash = Some((ok, message)),
                    Some(JobKind::Auto) => {
                        self.auto = None;
                        self.last_flash = Some((ok, message));
                    }
                    _ => {}
                }
            }
        }
        cx.notify();
    }

    // -- actions -----------------------------------------------------------

    fn open_firmware(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("Open Firmware").into()),
            // Start where the previous firmware came from.
            current_folder: crate::state::last_folder(),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| this.load_firmware(path, cx));
            }
        })
        .detach();
    }

    fn load_firmware(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        // One spelling per file, so the recent list holds it once.
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        match worker::summarize_firmware(&path) {
            Ok(summary) => {
                log::info!(
                    target: "tuxwlink",
                    "{}",
                    tf(
                        "Loaded {} ({}, {})",
                        &[
                            &summary.name,
                            &tr(summary.kind),
                            &worker::human_bytes(summary.total_bytes)
                        ]
                    )
                );
                if let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    crate::state::set_last_folder(folder);
                }
                self.recent = crate::state::with_recent(&self.recent, &path);
                crate::state::set_recent_firmware(&self.recent);
                self.firmware = Some(summary);
                self.last_flash = None;
            }
            Err(e) => {
                log::error!(target: "tuxwlink", "{e:#}");
                // A recent file that is gone; one that cannot be read now
                // (being rebuilt, say) stays on the list.
                if !path.exists()
                    && let Some(i) = self.recent.iter().position(|p| *p == path)
                {
                    self.recent.remove(i);
                    crate::state::set_recent_firmware(&self.recent);
                }
            }
        }
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.start(Job::Scan, JobKind::Scan, tr("Scanning probes"), cx);
    }

    fn flash_now(&mut self, cx: &mut Context<Self>) {
        if let Some((conn, opts)) = self.flash_job(cx) {
            self.start(Job::Flash(conn, opts), JobKind::Flash, tr("Preparing"), cx);
        }
    }

    /// Starts automatic flashing: every chip connected to the probe is
    /// flashed once with the current options.
    fn start_auto(&mut self, cx: &mut Context<Self>) {
        let Some((conn, flash)) = self.flash_job(cx) else {
            return;
        };
        let report = self.auto_report.then(|| {
            crate::state::reports_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join(format!(
                    "flash-{}.csv",
                    chrono::Local::now().format("%Y-%m-%d")
                ))
        });
        let opts = AutoOptions {
            flash,
            settle: Duration::from_millis(self.auto_settle_ms),
            erase_protected: self.auto_erase_protected,
            report,
            same_chip: self.auto_same_chip,
        };
        let stop = Arc::new(AtomicBool::new(false));
        self.auto = Some(AutoRun {
            stop: stop.clone(),
            phase: AutoPhase::Waiting,
            ok: 0,
            failed: 0,
            skipped: 0,
            batch: None,
        });
        self.last_flash = None;
        self.start(
            Job::Auto(conn, opts, stop),
            JobKind::Auto,
            tr("Waiting for a chip…"),
            cx,
        );
    }

    /// Ends automatic flashing after the chip being flashed (if any).
    fn stop_auto(&mut self, cx: &mut Context<Self>) {
        if let Some(run) = &self.auto {
            run.stop.store(true, Ordering::Relaxed);
            if let Some(busy) = &mut self.busy
                && run.phase != AutoPhase::Flashing
            {
                busy.label = tr("Stopping…").into();
            }
        }
        cx.notify();
    }

    fn auto_stopping(&self) -> bool {
        self.auto
            .as_ref()
            .is_some_and(|r| r.stop.load(Ordering::Relaxed))
    }

    /// Plays the desktop's "complete" or "error" sound.
    fn play_sound(ok: bool) {
        let id = if ok { "complete" } else { "dialog-error" };
        let spawned = std::process::Command::new("canberra-gtk-play")
            .args(["-i", id, "-d", "TuxWLink"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if spawned.is_err() {
            let _ = std::process::Command::new("paplay")
                .arg(format!("/usr/share/sounds/freedesktop/stereo/{id}.oga"))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    }

    /// Saves the flash and automatic-flashing options for the next start.
    fn save_settings(&self) {
        crate::state::set_settings(&[
            ("erase_before", self.erase_before.to_string()),
            ("verify", self.verify.to_string()),
            ("run_after", self.run_after.to_string()),
            ("protect_after", self.protect_after.to_string()),
            ("auto_settle_ms", self.auto_settle_ms.to_string()),
            (
                "auto_erase_protected",
                self.auto_erase_protected.to_string(),
            ),
            ("auto_sound", self.auto_sound.to_string()),
            ("auto_report", self.auto_report.to_string()),
            ("auto_same_chip", self.auto_same_chip.to_string()),
        ]);
    }

    /// Connection and options of a flash from the current state, or `None`
    /// (with the reason in the log).
    fn flash_job(&mut self, cx: &mut Context<Self>) -> Option<(Conn, FlashOptions)> {
        let Some(fw) = self.firmware.clone() else {
            log::info!(target: "tuxwlink", "{}", tr("Open a firmware file first"));
            return None;
        };
        let Some(conn) = self.conn() else {
            log::error!(target: "tuxwlink", "{}", tr("No usable WCH-Link in RV mode"));
            return None;
        };
        let address = if fw.is_binary() {
            match parse_address(self.address.read(cx).text()) {
                Ok(a) => a,
                Err(e) => {
                    log::error!(target: "tuxwlink", "{e}");
                    return None;
                }
            }
        } else {
            None
        };
        let opts = FlashOptions {
            path: fw.path.clone(),
            address,
            erase: self.erase_before,
            verify: self.verify,
            run: self.run_after,
            sdi_print: self.sdi_print && self.run_after && self.sdi_supported(),
            protect: self.protect_after,
        };
        Some((conn, opts))
    }

    fn with_conn(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(Conn) -> (Job, JobKind, &'static str),
    ) {
        match self.conn() {
            Some(conn) => {
                let (job, kind, label) = f(conn);
                self.start(job, kind, label, cx);
            }
            None => log::error!(target: "tuxwlink", "{}", tr("No usable WCH-Link in RV mode")),
        }
    }

    fn confirmed(&mut self, what: Confirm, cx: &mut Context<Self>) {
        self.dialog = None;
        match what {
            Confirm::RemoveRules => self.remove_udev(cx),
            Confirm::Erase => {
                let method = self.erase_method;
                // Special erases need the family of the detected chip.
                let detected = self.target.as_ref().map(|t| t.family);
                let chip = detected;
                self.with_conn(cx, |mut conn| {
                    if method != EraseMethod::Default {
                        conn.chip = chip;
                    }
                    (Job::Erase(conn, method), JobKind::Erase, tr("Erasing"))
                });
            }
            Confirm::Protect => self.with_conn(cx, |c| {
                (Job::Protect(c, true), JobKind::Protect, tr("Protecting"))
            }),
            Confirm::Unprotect => self.with_conn(cx, |c| {
                (Job::Protect(c, false), JobKind::Protect, tr("Unprotecting"))
            }),
            Confirm::ModeSwitch { to_dap } => {
                if let Some(p) = self.probe() {
                    let job = Job::ModeSwitch {
                        selector: p.selector.clone(),
                        to_dap,
                    };
                    self.start(job, JobKind::ModeSwitch, tr("Switching mode"), cx);
                }
            }
        }
        cx.notify();
    }

    fn set_power(&mut self, five_volt: bool, on: bool, cx: &mut Context<Self>) {
        let Some(p) = self.rv_probe() else { return };
        let selector = p.selector.clone();
        let cmd = match (five_volt, on) {
            (false, true) => SetPower::Enable3v3,
            (false, false) => SetPower::Disable3v3,
            (true, true) => SetPower::Enable5v,
            (true, false) => SetPower::Disable5v,
        };
        let previous = if five_volt {
            self.power_5v
        } else {
            self.power_3v3
        };
        if self.is_busy() {
            return;
        }
        if five_volt {
            self.power_5v = on;
        } else {
            self.power_3v3 = on;
        }
        self.start(
            Job::Power { selector, cmd },
            JobKind::Power {
                five_volt,
                previous,
            },
            tr("Switching power"),
            cx,
        );
    }

    fn open_menu(&mut self, menu: Menu, e: &ClickEvent, cx: &mut Context<Self>) {
        let pos = e.position();
        self.menu = if self.menu.map(|(m, _)| m) == Some(menu) {
            None
        } else {
            Some((menu, pos))
        };
        cx.notify();
    }

    /// Log lines on show: debug ones only with Verbose on.
    fn visible_logs(&self) -> impl Iterator<Item = &LogLine> {
        let verbose = self.verbose;
        self.logs
            .iter()
            .filter(move |l| verbose || l.level <= log::Level::Info)
    }

    fn copy_log(&mut self, cx: &mut Context<Self>) {
        let text = self
            .visible_logs()
            .map(|l| format!("{} {:<5} {}", l.time, l.level, l.message))
            .collect::<Vec<_>>()
            .join("\n");
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        log::info!(target: "tuxwlink", "{}", tr("Log copied to clipboard"));
    }
}

/// The desktop's light/dark preference, overridable with
/// `TUXWLINK_COLOR_SCHEME=light|dark`.
pub fn appearance(window: &Window) -> gpui::WindowAppearance {
    match std::env::var("TUXWLINK_COLOR_SCHEME").as_deref() {
        Ok("dark") => gpui::WindowAppearance::Dark,
        Ok("light") => gpui::WindowAppearance::Light,
        _ => window.appearance(),
    }
}

/// Width of `text` in the UI font.
fn text_width(window: &Window, cx: &App, text: &str, size: f32, weight: FontWeight) -> f32 {
    shaped_width(window, theme(cx).font.clone(), text, size, weight)
}

/// Width of `text` in `font`.
fn shaped_width(
    window: &Window,
    font: gpui::SharedString,
    text: &str,
    size: f32,
    weight: FontWeight,
) -> f32 {
    let mut style = window.text_style();
    style.font_family = font;
    style.font_weight = weight;
    let run = style.to_run(text.len());
    f32::from(
        window
            .text_system()
            .shape_line(text.to_string().into(), px(size), &[run], None)
            .width,
    )
}

/// Inner width of a boxed list on the flash page.
fn card_width(window: &Window) -> f32 {
    let inset = match window.window_decorations() {
        Decorations::Client { tiling } if !tiling.is_tiled() => f32::from(CSD_INSET),
        _ => 0.,
    };
    // Page padding 12 + list border 1 on each side, at most the page width.
    (f32::from(window.viewport_size().width) - 2. * inset - 24.).min(560.) - 2.
}

fn parse_address(text: &str) -> Result<Option<u32>, String> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let hex = t
        .strip_prefix("0x")
        .or_else(|| t.strip_prefix("0X"))
        .unwrap_or(t);
    u32::from_str_radix(hex, 16)
        .map(Some)
        .map_err(|_| tf("“{}” is not a valid hexadecimal address", &[&t]))
}

// ---------------------------------------------------------------------------
// Rendering

impl Focusable for TuxWlink {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TuxWlink {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        self.address.update(cx, |e, _| {
            e.text_color = t.fg;
            e.placeholder_color = alpha(t.fg, 0.35);
            e.cursor_color = t.accent_fg;
            e.selection_color = alpha(t.accent_bg, 0.3);
        });

        let decorations = window.window_decorations();
        let tiling = match decorations {
            Decorations::Client { tiling } => Some(tiling),
            Decorations::Server => None,
        };
        let csd = tiling.is_some();
        if let Some(tiling) = tiling {
            window.set_client_inset(if tiling.is_tiled() { px(0.) } else { CSD_INSET });
        }

        let body = self.render_flash_page(window, cx).into_any_element();

        let content = div()
            .id("window-content")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.window_bg)
            .text_color(t.fg)
            .font_family(t.font.clone())
            .text_size(px(14.))
            .line_height(px(19.))
            .cursor(CursorStyle::Arrow)
            .on_mouse_move(|_, _, cx| cx.stop_propagation())
            .key_context("TuxWlink")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &OpenFirmware, _, cx| this.open_firmware(cx)))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.refresh(cx)))
            .on_action(cx.listener(|this, _: &FlashNow, _, cx| this.flash_now(cx)))
            .on_action(cx.listener(|_, _: &Quit, _, cx| cx.quit()))
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| {
                this.menu = None;
                this.dialog = None;
                cx.notify();
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if let Some(path) = paths.paths().first() {
                    this.load_firmware(path.clone(), cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    // Clicking elsewhere takes focus out of the address entry.
                    if !this.address.read(cx).is_focused(window) {
                        return;
                    }
                    window.focus(&this.focus);
                    cx.notify();
                }),
            )
            .child(self.render_headerbar(csd, cx))
            .child(div().flex_1().min_h_0().flex().flex_col().child(body))
            .children(self.render_menu(cx))
            .children(self.render_dialog(cx))
            .when_some(tiling, |d, tiling| {
                d.when(!(tiling.top || tiling.left), |d| {
                    d.rounded_tl(WINDOW_RADIUS)
                })
                .when(!(tiling.top || tiling.right), |d| {
                    d.rounded_tr(WINDOW_RADIUS)
                })
                .when(!(tiling.bottom || tiling.left), |d| {
                    d.rounded_bl(WINDOW_RADIUS)
                })
                .when(!(tiling.bottom || tiling.right), |d| {
                    d.rounded_br(WINDOW_RADIUS)
                })
                .when(!tiling.is_tiled(), |d| {
                    d.border_1()
                        .border_color(alpha(
                            gpui::black(),
                            if t.mode == crate::theme::Mode::Dark {
                                0.75
                            } else {
                                0.18
                            },
                        ))
                        .shadow(vec![gpui::BoxShadow {
                            color: alpha(gpui::black(), 0.22),
                            blur_radius: CSD_INSET / 1.4,
                            spread_radius: px(0.),
                            offset: point(px(0.), px(2.)),
                        }])
                })
            });

        // Client-side frame: transparent margin with resize handles.
        div()
            .id("window-backdrop")
            .size_full()
            .bg(gpui::transparent_black())
            .map(|d| match tiling {
                None => d,
                Some(tiling) => d
                    .child(
                        canvas(
                            |_bounds, window, _| {
                                window.insert_hitbox(
                                    gpui::Bounds::new(
                                        point(px(0.), px(0.)),
                                        window.window_bounds().get_bounds().size,
                                    ),
                                    HitboxBehavior::Normal,
                                )
                            },
                            move |_bounds, hitbox, window, _| {
                                let size = window.window_bounds().get_bounds().size;
                                let Some(edge) =
                                    resize_edge(window.mouse_position(), CSD_INSET, size)
                                else {
                                    return;
                                };
                                window.set_cursor_style(
                                    match edge {
                                        ResizeEdge::Top | ResizeEdge::Bottom => {
                                            CursorStyle::ResizeUpDown
                                        }
                                        ResizeEdge::Left | ResizeEdge::Right => {
                                            CursorStyle::ResizeLeftRight
                                        }
                                        ResizeEdge::TopLeft | ResizeEdge::BottomRight => {
                                            CursorStyle::ResizeUpLeftDownRight
                                        }
                                        ResizeEdge::TopRight | ResizeEdge::BottomLeft => {
                                            CursorStyle::ResizeUpRightDownLeft
                                        }
                                    },
                                    &hitbox,
                                );
                            },
                        )
                        .size_full()
                        .absolute(),
                    )
                    .when(!tiling.top, |d| d.pt(CSD_INSET))
                    .when(!tiling.bottom, |d| d.pb(CSD_INSET))
                    .when(!tiling.left, |d| d.pl(CSD_INSET))
                    .when(!tiling.right, |d| d.pr(CSD_INSET))
                    .on_mouse_move(|_, window, _| window.refresh())
                    .on_mouse_down(MouseButton::Left, |e, window, _| {
                        let size = window.window_bounds().get_bounds().size;
                        if let Some(edge) = resize_edge(e.position, CSD_INSET, size) {
                            window.start_window_resize(edge);
                        }
                    }),
            })
            .child(content)
    }
}

/// Only the left and right borders resize: the window height is fixed.
fn resize_edge(pos: Point<Pixels>, inset: Pixels, size: Size<Pixels>) -> Option<ResizeEdge> {
    if pos.x < inset {
        Some(ResizeEdge::Left)
    } else if pos.x > size.width - inset {
        Some(ResizeEdge::Right)
    } else {
        None
    }
}

impl TuxWlink {
    /// "EN ▾" button of the header bar; opens the language menu.
    fn language_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = theme(cx).clone();
        let open = self.menu.map(|(m, _)| m) == Some(Menu::Language);
        div()
            .id("hb-lang")
            .flex()
            .items_center()
            .gap(px(3.))
            .h(px(28.))
            .pl(px(9.))
            .pr(px(6.))
            .rounded(px(6.))
            .text_size(px(12.5))
            .font_weight(FontWeight::BOLD)
            .cursor_pointer()
            .when(open, |d| d.bg(t.button_active))
            .when(!open, |d| d.hover(|s| s.bg(t.flat_hover)))
            .child(i18n::lang().short())
            .child(icon("pan-down", 12., t.fg).when(open, |s| {
                s.with_transformation(gpui::Transformation::rotate(gpui::percentage(0.5)))
            }))
            .on_click(cx.listener(|this, e, _, cx| this.open_menu(Menu::Language, e, cx)))
    }

    /// Switches the interface language and keeps it for the next start.
    fn set_language(&mut self, lang: Lang, cx: &mut Context<Self>) {
        i18n::set_lang(lang);
        crate::state::set_language(lang.code());
        // Probe notes (errors, "no access") are worded at scan time.
        if !self.is_busy() {
            self.start(Job::Scan, JobKind::SilentScan, tr("Scanning probes"), cx);
        }
        cx.notify();
    }

    fn render_headerbar(&mut self, csd: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();

        div()
            .id("headerbar")
            .relative()
            .flex_none()
            .h(px(40.))
            .px(px(6.))
            .flex()
            .items_center()
            .gap(px(4.))
            .bg(t.headerbar_bg)
            .border_b_1()
            .border_color(t.headerbar_shade)
            .when(csd, |d| d.rounded_t(WINDOW_RADIUS))
            // No double-click maximise: the window height is fixed.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            .on_mouse_down(MouseButton::Right, |e, window, _| {
                window.show_window_menu(e.position)
            })
            // Title, centred on the whole bar regardless of the buttons.
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_weight(FontWeight::BOLD)
                    .child("TuxWLink"),
            )
            // Start: language
            .child(
                div()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(self.language_button(cx)),
            )
            .child(div().flex_1())
            // End: menu + window controls
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new("hb-menu")
                            .icon("open-menu")
                            .tooltip(tr("Main Menu"))
                            .flat()
                            .toggled(self.menu.map(|(m, _)| m) == Some(Menu::Main))
                            .on_click(
                                cx.listener(|this, e, _, cx| this.open_menu(Menu::Main, e, cx)),
                            ),
                    )
                    .when(csd, |d| {
                        d.child(div().w(px(6.)))
                            .child(
                                Button::new("hb-close")
                                    .icon("window-close")
                                    .tooltip(tr("Close"))
                                    .circular()
                                    .on_click(|_, window, _| window.remove_window()),
                            )
                            .child(div().w(px(4.)))
                    }),
            )
    }

    /// Main page: a centred column with the controls on top and the log
    /// filling the rest of the (fixed-height) window. The controls scroll on
    /// their own if they ever outgrow the space; the log keeps at least 160 px.
    fn page_scaffold(controls: impl IntoElement, log: impl IntoElement) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .justify_center()
            .px(px(12.))
            .pt(px(12.))
            .pb(px(12.))
            .child(
                div()
                    .w_full()
                    .max_w(px(560.))
                    .h_full()
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .child(
                        div()
                            .id("controls-scroll")
                            .flex_shrink()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(controls),
                    )
                    .child(log),
            )
    }

    fn render_flash_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let maint_icons = self.maintenance_icon_level(window, cx);
        let target_compact = self.target_compact_level(window, cx);
        let t = theme(cx).clone();
        let busy = self.is_busy();
        let flashing = matches!(self.busy.as_ref().map(|b| b.kind), Some(JobKind::Flash));
        let auto_running = self.auto.is_some();

        // Start-address entry, only shown for raw binaries.
        let address_focused = self.address.read(cx).is_focused(window);
        let entry_box = div()
            .w(px(130.))
            .h(px(28.))
            .px(px(8.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .bg(t.button_bg)
            .font_family(t.mono_font.clone())
            .text_size(px(13.))
            .when(address_focused, |d| {
                d.border_2()
                    .border_color(alpha(t.accent_bg, 0.6))
                    .px(px(6.))
            })
            .child(self.address.clone());

        // -- firmware -------------------------------------------------------
        // Same box for "no file" and "file loaded", so picking a firmware never
        // changes the height of the block (or moves anything below it).
        let fw_box = div()
            .id("firmware")
            .flex()
            .items_center()
            .gap(px(12.))
            .px(px(14.))
            .py(px(12.))
            .h(px(64.))
            .rounded(px(10.))
            .border_2()
            .drag_over::<ExternalPaths>(move |s, _, _, _| {
                s.border_color(t.accent_bg).bg(alpha(t.accent_bg, 0.08))
            });
        let text = |title: gpui::SharedString, subtitle: gpui::SharedString| {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(div().font_weight(FontWeight::BOLD).truncate().child(title))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(t.fg_dim)
                        .truncate()
                        .child(subtitle),
                )
        };
        // Recent firmware, other than the one loaded now.
        let current = self.firmware.as_ref().map(|f| f.path.as_path());
        let recent_offered = self.recent.iter().any(|p| Some(p.as_path()) != current);
        let recent_open = self.menu.map(|(m, _)| m) == Some(Menu::Recent);
        let recent_button = |flat: bool| {
            Button::new("fw-recent")
                .icon("document-open-recent")
                // No hint over the open menu.
                .when(!recent_open, |b| b.tooltip(tr("Recent Firmware")))
                .toggled(recent_open)
                .disabled(busy)
                .when(flat, |b| b.flat())
                .on_click(cx.listener(|this, e, _, cx| this.open_menu(Menu::Recent, e, cx)))
        };
        let firmware = match &self.firmware {
            None => fw_box
                .border_dashed()
                .border_color(alpha(t.fg, 0.18))
                .child(icon("document-large", 36., alpha(t.fg, 0.4)))
                .child(text(
                    tr("No Firmware Selected").into(),
                    tr("Drop an ELF, Intel HEX or BIN file here").into(),
                ))
                .child(
                    Button::new("open-fw")
                        .icon("folder-open")
                        .label(tr("Open…"))
                        .on_click(cx.listener(|this, _, _, cx| this.open_firmware(cx))),
                )
                .when(recent_offered, |d| d.child(recent_button(false)))
                .into_any_element(),
            Some(fw) => {
                let size = worker::human_bytes(fw.total_bytes);
                let kind = tr(fw.kind);
                let summary = match fw.sections.as_slice() {
                    // Raw binaries carry no address: it is entered on the right.
                    [] => tf("{} · {} · start address:", &[&kind, &size]),
                    [(addr, _)] => tf("{} · {} · at {}", &[&kind, &size, &format!("0x{addr:08x}")]),
                    sections => tf(
                        "{} · {} · {} sections from {}",
                        &[
                            &kind,
                            &size,
                            &sections.len(),
                            &format!(
                                "0x{:08x}",
                                sections.iter().map(|(a, _)| *a).min().unwrap_or(0)
                            ),
                        ],
                    ),
                };
                fw_box
                    .border_color(t.border)
                    .bg(t.card_bg)
                    .child(icon("document-large", 36., t.accent_fg))
                    .child(text(fw.name.clone().into(), summary.into()))
                    .when(fw.is_binary(), |d| d.child(entry_box))
                    .child(
                        Button::new("fw-change")
                            .icon("folder-open")
                            .flat()
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.open_firmware(cx))),
                    )
                    .when(recent_offered, |d| d.child(recent_button(true)))
                    .child(
                        Button::new("fw-clear")
                            .icon("window-close")
                            .tooltip(tr("Remove the firmware file"))
                            .flat()
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.firmware = None;
                                this.last_flash = None;
                                cx.notify();
                            })),
                    )
                    .into_any_element()
            }
        };

        // -- connection -----------------------------------------------------
        let menu = self.menu.map(|(m, _)| m);
        // Short state for the probe picker: its mode, or that none is attached.
        let probe_value = match self.probe() {
            None => tr("None").to_string(),
            Some(p) if p.mode == ProbeMode::Dap => "DAP".into(),
            Some(_) => "RV".into(),
        };
        let probe_sub = match self.probe() {
            None => tr("No WCH-Link connected").to_string(),
            Some(p) => match (&p.details, &p.error, p.mode) {
                (_, _, ProbeMode::Dap) => {
                    tr("In DAP mode — switch to RV mode from this menu").into()
                }
                (_, Some(err), _) => err.clone(),
                (Some(d), _, _) => format!(
                    "{} · {}",
                    d.variant,
                    d.firmware.split(" (").next().unwrap_or(&d.firmware)
                ),
                _ => String::new(),
            },
        };
        let speed = SPEEDS
            .iter()
            .find(|s| s.0 == self.speed)
            .copied()
            .unwrap_or(SPEEDS[0]);

        // Compact dropdown: icon + short value + chevron, opens its own menu.
        let picker = |id: &'static str, icon_name: &'static str, value: String, which: Menu| {
            let open = menu == Some(which);
            div()
                .id(id)
                .flex_none()
                .flex()
                .items_center()
                .gap(px(5.))
                .h(px(28.))
                .px(px(8.))
                .rounded(px(6.))
                .text_size(px(12.5))
                .text_color(t.fg_dim)
                .cursor_pointer()
                .when(open, |d| d.bg(t.button_active))
                .when(!open, |d| d.bg(t.button_bg).hover(|s| s.bg(t.button_hover)))
                .child(icon(icon_name, 14., t.fg))
                .child(value)
                .child(icon("pan-down", 12., t.fg).when(open, |s| {
                    s.with_transformation(gpui::Transformation::rotate(gpui::percentage(0.5)))
                }))
                .on_click(cx.listener(move |this, e, _, cx| {
                    cx.stop_propagation();
                    this.open_menu(which, e, cx)
                }))
        };

        let connection = boxed_list(
            cx,
            vec![any(Row::new("row-probe", tr("Probe"))
                .icon("usb")
                .subtitle(probe_sub)
                .suffix(picker(
                    "pick-speed",
                    "flash",
                    speed.2.to_string(),
                    Menu::Speed,
                ))
                .suffix(picker(
                    "pick-probe",
                    "usb",
                    probe_value,
                    Menu::Probe,
                )))],
        );

        // -- action ---------------------------------------------------------
        let can_flash = self.firmware.is_some() && self.conn().is_some() && !busy;
        // Status under the button: progress while a job runs, otherwise the
        // last flash result. Fixed height, so nothing below it ever shifts.
        let job = self.busy.as_ref().filter(|b| b.kind != JobKind::SilentScan);
        let result_label = |ok: Option<bool>, msg: String| {
            let (color, name) = match ok {
                Some(true) => (t.success, "dialog-ok"),
                Some(false) => (t.error, "dialog-error"),
                None => (t.warning, "dialog-warning"),
            };
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_color(color)
                .child(icon(name, 12., color))
                .child(div().min_w_0().truncate().child(msg))
        };
        let (label, percent, fraction, active) = match (job, self.last_flash.clone()) {
            // Automatic flashing: the chip in the fixture and what became of it.
            (Some(b), _) if self.auto.is_some() => {
                let run = self.auto.as_ref().expect("checked");
                let stopping = self.auto_stopping() && run.phase != AutoPhase::Flashing;
                let label = match &run.phase {
                    _ if stopping => div().text_color(t.fg_dim).child(tr("Stopping…")),
                    AutoPhase::Done(outcome, msg) => result_label(
                        match outcome {
                            AutoOutcome::Ok => Some(true),
                            AutoOutcome::Failed => Some(false),
                            AutoOutcome::Skipped => None,
                        },
                        format!("{} · {msg}", tr("Replace the chip")),
                    ),
                    AutoPhase::Waiting if run.batch.is_some() => {
                        div().text_color(t.fg_dim).child(format!(
                            "{} · {}",
                            b.label,
                            tf("Batch: {}", &[&run.batch.as_deref().unwrap_or_default()])
                        ))
                    }
                    _ => div().text_color(t.fg_dim).child(b.label.clone()),
                };
                let fraction = match &run.phase {
                    AutoPhase::Flashing => b.fraction,
                    AutoPhase::Done(AutoOutcome::Ok, _) => 1.,
                    _ => 0.,
                };
                (label, None, fraction, run.phase == AutoPhase::Flashing)
            }
            // Every visible job (flash, detect, erase, reset …) reports here.
            (Some(b), _) => (
                div().text_color(t.fg_dim).child(b.label.clone()),
                Some(b.fraction),
                b.fraction,
                true,
            ),
            // Idle after a flash: its result; a full bar if it succeeded.
            (None, Some((ok, msg))) => (
                result_label(Some(ok), msg),
                ok.then_some(1.),
                if ok { 1. } else { 0. },
                false,
            ),
            (None, None) => (
                div().text_color(t.fg_dim).child(tr("Ready")),
                None,
                0.,
                false,
            ),
        };
        // Always shown, so nothing around it moves when a job starts.
        let status = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .text_size(px(12.))
            .child(
                div()
                    .w_full()
                    .h(px(16.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .children(percent.map(|f| {
                        div()
                            .text_color(t.fg_dim)
                            .child(format!("{:.0} %", f * 100.))
                    }))
                    // Counters of the automatic run: flashed, failed, skipped.
                    .children(self.auto.as_ref().map(|run| {
                        let count = |name: &'static str, color, n: u32| {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(3.))
                                .text_color(color)
                                .font_weight(FontWeight::BOLD)
                                .child(icon(name, 12., color))
                                .child(n.to_string())
                        };
                        div()
                            .flex()
                            .gap(px(10.))
                            .child(count("dialog-ok", t.success, run.ok))
                            .child(count("dialog-error", t.error, run.failed))
                            .when(run.skipped > 0, |d| {
                                d.child(count("dialog-warning", t.warning, run.skipped))
                            })
                    })),
            )
            .child(progress_bar(cx, fraction, active));
        let action = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        Button::new("flash")
                            .suggested()
                            .pill()
                            .icon("flash")
                            .label(if flashing {
                                tr("Flashing…")
                            } else {
                                tr("Flash")
                            })
                            .loading(flashing)
                            .disabled(!can_flash)
                            .on_click(cx.listener(|this, _, _, cx| this.flash_now(cx))),
                    )
                    .child(if auto_running {
                        Button::new("auto")
                            .pill()
                            .destructive()
                            .icon("media-playback-stop")
                            .label(tr("Stop"))
                            .disabled(self.auto_stopping())
                            .on_click(cx.listener(|this, _, _, cx| this.stop_auto(cx)))
                    } else {
                        Button::new("auto")
                            .pill()
                            .icon("auto-flash")
                            .label(tr("Auto"))
                            .disabled(!can_flash)
                            .on_click(cx.listener(|this, _, _, cx| this.start_auto(cx)))
                    })
                    .child(
                        Button::new("flash-options")
                            .pill_icon()
                            .icon("emblem-system")
                            .tooltip(tr("Flash Options"))
                            .toggled(menu == Some(Menu::FlashOptions))
                            .disabled(flashing || auto_running)
                            .on_click(cx.listener(|this, e, _, cx| {
                                this.open_menu(Menu::FlashOptions, e, cx)
                            })),
                    ),
            )
            .child(status);

        let log = self.render_log(window, cx);
        Self::page_scaffold(
            div()
                .flex()
                .flex_col()
                .gap(px(16.))
                .children(self.render_access_banner(cx))
                .child(firmware)
                .child(connection)
                .child(self.render_chip_block(maint_icons, target_compact, cx))
                .child(action),
            log,
        )
    }

    fn sdi_supported(&self) -> bool {
        self.rv_probe()
            .and_then(|p| p.details.as_ref())
            .is_some_and(|d| d.supports_sdi)
    }

    /// AdwBanner-style notice when the selected probe's udev rule is missing.
    fn render_access_banner(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let probe = self.probe().filter(|p| p.no_access)?;
        let t = theme(cx).clone();
        let busy = self.is_busy();
        let kind = self.busy.as_ref().map(|b| b.kind);
        let rv = probe.mode == ProbeMode::Rv;
        let installing = kind == Some(JobKind::InstallRules);
        let pid = if rv { "8010" } else { "8012" };
        Some(
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(12.))
            .rounded(px(10.))
            .bg(alpha(t.warning, 0.14))
            .border_1()
            .border_color(alpha(t.warning, 0.35))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(icon("dialog-warning", 16., t.warning))
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .child(tr("No Access to the Probe")),
                    ),
            )
            .child(div().text_size(px(12.5)).text_color(t.fg_dim).child(tf(
                "Your user may not open USB device 1a86:{} ({} mode). Install udev rules for both probe modes (1a86:8010 and 1a86:8012); no replug is needed.",
                &[&pid, &if rv { "RV" } else { "DAP" }],
            )))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("rules-copy")
                            .icon("edit-copy")
                            .label(tr("Copy Command"))
                            .flat()
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    crate::udev::manual_install_commands(),
                                ));
                                log::info!(target: "tuxwlink", "{}", tr("Command copied — run it in a terminal"));
                            })),
                    )
                    .child(
                        Button::new("rules-install")
                            .suggested()
                            .label(tr("Install Rules…"))
                            .loading(installing)
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.install_udev(cx)
                            })),
                    ),
            )
        )
    }

    /// Detected target: chip, id, flash size, UID and read protection.
    /// Target and maintenance rows in one boxed list. Target rows dim without
    /// a usable probe, maintenance rows until the chip has been detected.
    fn render_chip_block(
        &self,
        maint_icons: u8,
        target_compact: u8,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let connected = self.rv_probe().is_some();
        let ready = connected && self.target.is_some();
        let dim = |rows: Vec<AnyElement>, on: bool| {
            rows.into_iter()
                .map(|row| {
                    div()
                        .when(!on, |d| d.opacity(0.5))
                        .child(row)
                        .into_any_element()
                })
                .collect::<Vec<_>>()
        };
        let mut rows = dim(self.target_rows(target_compact, cx), connected);
        rows.extend(dim(self.maintenance_rows(maint_icons, cx), ready));
        boxed_list(cx, rows)
    }

    /// Title (model and flash size) and subtitle (UID) of a detected chip.
    fn target_text(target: &TargetInfo) -> (String, Option<String>) {
        let name = target
            .chip_name
            .clone()
            .unwrap_or_else(|| format!("{:?}", target.family));
        let title = match target.flash_kb {
            Some(kb) => format!("{name} · {kb} KiB"),
            None => name,
        };
        (title, target.uid.as_ref().map(|uid| format!("UID {uid}")))
    }

    fn protection_label(protected: bool) -> &'static str {
        if protected {
            tr("Protected")
        } else {
            tr("Not protected")
        }
    }

    /// The chip: one row before and after detection, so that nothing below
    /// it moves when a chip is detected.
    fn target_rows(&self, compact: u8, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = theme(cx).clone();
        let kind = self.busy.as_ref().map(|b| b.kind);
        let connected = self.rv_probe().is_some();
        let usable = connected && !self.is_busy();
        let detect_button = Button::new("detect")
            .icon("chip")
            .map(|b| {
                if compact == 0 {
                    b.label(tr("Detect"))
                } else {
                    b.tooltip(tr("Detect"))
                }
            })
            .loading(kind == Some(JobKind::Detect))
            .disabled(!usable)
            .on_click(cx.listener(|this, _, _, cx| {
                this.with_conn(cx, |c| (Job::Detect(c), JobKind::Detect, tr("Detecting")))
            }));
        let row = match &self.target {
            None => Row::new("tg-none", tr("Not detected yet"))
                .icon("chip")
                .subtitle(tr("Wire SWDIO/SWCLK (or SDI) and press Detect")),
            Some(target) => {
                let (title, subtitle) = Self::target_text(target);
                let mut row = Row::new("tg-chip", title).icon("chip");
                if let Some(subtitle) = subtitle {
                    row = row.subtitle(subtitle);
                }
                if let Some(protected) = target.read_protected {
                    let color = if protected { t.warning } else { t.success };
                    row = if compact >= 2 {
                        row.suffix(icon(if protected { "lock" } else { "unlock" }, 14., color))
                    } else {
                        row.suffix(tag(Self::protection_label(protected), color))
                    };
                }
                if let Some(uid) = target.uid.clone() {
                    row = row.suffix(
                        Button::new("tg-uid-copy")
                            .icon("edit-copy")
                            .tooltip(tr("Copy UID"))
                            .flat()
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(uid.clone()));
                                log::info!(target: "tuxwlink", "{}", tr("Unique ID copied"));
                            })),
                    );
                }
                row
            }
        };
        vec![any(row.suffix(detect_button))]
    }

    /// Reset / erase / read-protection actions; inert until a usable probe
    /// is connected and Detect has identified the chip.
    /// Labels of the maintenance row, from the first to drop.
    fn maintenance_labels() -> [&'static str; 4] {
        [tr("Reset"), tr("Unlock…"), tr("Lock…"), tr("Erase…")]
    }

    /// Which of Unlock and Lock the maintenance row offers: only the one
    /// that changes the detected chip, both while its state is unknown.
    fn protection_buttons(&self) -> (bool, bool) {
        match self.target.as_ref().and_then(|t| t.read_protected) {
            Some(true) => (true, false),
            Some(false) => (false, true),
            None => (true, true),
        }
    }

    /// How many maintenance buttons lose their label (0–4, in the order of
    /// `maintenance_labels`, Unlock and Lock together) so that the row fits
    /// the window: longer translations need more room than English.
    fn maintenance_icon_level(&self, window: &Window, cx: &mut Context<Self>) -> u8 {
        let measure =
            |text: &str, size: f32, weight: FontWeight| text_width(window, cx, text, size, weight);
        let available = card_width(window);
        let (unlock, lock) = self.protection_buttons();
        let shown = [true, unlock, lock, true];
        let buttons = shown.iter().filter(|&&s| s).count();
        // Row padding and the gaps between the buttons and the spacer.
        let fixed = 24. + buttons as f32 * 6.;
        // Icon 14 + gap 5 + padding 2×10 around a label; 28 without one.
        let labelled: Vec<f32> = Self::maintenance_labels()
            .iter()
            .map(|l| measure(l, 14., FontWeight::BOLD) + 39.)
            .collect();
        let width = |level: u8| {
            let icon_only = |i: usize| match i {
                0 => level >= 1,
                1 | 2 => level >= 2,
                _ => level >= 3,
            };
            fixed
                + (0..4)
                    .filter(|&i| shown[i])
                    .map(|i| if icon_only(i) { 28. } else { labelled[i] })
                    .sum::<f32>()
        };
        (0..3).find(|&l| width(l) <= available).unwrap_or(3)
    }

    /// How compact the row of a detected chip is, so that the chip name and
    /// UID fit: 0 as is, 1 Detect without its label, 2 also the protection
    /// state as a lock icon instead of a tag.
    fn target_compact_level(&self, window: &Window, cx: &mut Context<Self>) -> u8 {
        let Some(target) = &self.target else {
            return 0;
        };
        let measure =
            |text: &str, size: f32, weight: FontWeight| text_width(window, cx, text, size, weight);
        let (title, subtitle) = Self::target_text(target);
        let text = measure(&title, 14., FontWeight::NORMAL).max(
            subtitle
                .as_deref()
                .map_or(0., |s| measure(s, 12., FontWeight::NORMAL)),
        );
        // Row padding, chip icon and its gap, the gaps before the suffixes.
        let mut fixed = 24. + 14. + 10. + text;
        if target.uid.is_some() {
            fixed += 10. + 28.;
        }
        let tag = target.read_protected.map_or(0., |p| {
            10. + measure(Self::protection_label(p), 11., FontWeight::BOLD) + 16.
        });
        // Detect: icon 14 + gap 5 + padding 2×10 around the label; 28 without.
        let labelled = 10. + measure(tr("Detect"), 14., FontWeight::BOLD) + 39.;
        let available = card_width(window);
        if fixed + tag + labelled <= available {
            0
        } else if fixed + tag + 38. <= available {
            1
        } else {
            2
        }
    }

    fn maintenance_rows(&self, icons: u8, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let kind = self.busy.as_ref().map(|b| b.kind);
        let connected = self.rv_probe().is_some();
        // Only offered once Detect has identified the chip on this probe.
        let ready = connected && self.target.is_some();
        let usable = ready && !self.is_busy();
        let [reset_l, unlock_l, lock_l, erase_l] = Self::maintenance_labels();
        let (unlock, lock) = self.protection_buttons();
        // Without its label a button names its action on hover.
        let label = |b: Button, text: &'static str, hint: &'static str, keep: bool| {
            if keep { b.label(text) } else { b.tooltip(hint) }
        };
        vec![any(div()
            .flex()
            .items_center()
            .gap(px(6.))
            .min_h(px(44.))
            .px(px(12.))
            .py(px(6.))
            .child(
                Button::new("mt-reset-btn")
                    .shrink()
                    .icon("system-reboot")
                    .map(|b| label(b, reset_l, tr("Reset the chip"), icons < 1))
                    .loading(kind == Some(JobKind::Reset))
                    .disabled(!usable)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.with_conn(cx, |c| (Job::Reset(c), JobKind::Reset, tr("Resetting")))
                    })),
            )
            .when(unlock, |row| {
                row.child(
                    Button::new("mt-unprotect")
                        .shrink()
                        .icon("unlock")
                        .map(|b| label(b, unlock_l, tr("Remove read protection"), icons < 2))
                        // With both shown, Lock carries the spinner.
                        .loading(!lock && kind == Some(JobKind::Protect))
                        .disabled(!usable)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.dialog = Some(Dialog::Confirm(Confirm::Unprotect));
                            cx.notify();
                        })),
                )
            })
            .when(lock, |row| {
                row.child(
                    Button::new("mt-protect-btn")
                        .shrink()
                        .icon("lock")
                        .map(|b| label(b, lock_l, tr("Enable read protection"), icons < 2))
                        .loading(kind == Some(JobKind::Protect))
                        .disabled(!usable)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.dialog = Some(Dialog::Confirm(Confirm::Protect));
                            cx.notify();
                        })),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("mt-erase-btn")
                    .shrink()
                    .destructive()
                    .icon("edit-clear")
                    .map(|b| label(b, erase_l, tr("Erase the flash"), icons < 3))
                    .loading(kind == Some(JobKind::Erase))
                    .disabled(!usable)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dialog = Some(Dialog::Confirm(Confirm::Erase));
                        cx.notify();
                    })),
            ))]
    }

    fn power_toggle(
        &self,
        five_volt: bool,
        cx: &mut Context<Self>,
    ) -> impl Fn(bool, &mut Window, &mut App) + 'static {
        let listener =
            cx.listener(move |this, on: &bool, _, cx| this.set_power(five_volt, *on, cx));
        move |on, window, cx| listener(&on, window, cx)
    }

    /// Activity log at the bottom of the window; fills the remaining height.
    fn render_log(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = theme(cx).clone();
        let scrollbar = self.log_scrollbar(cx);
        let visible = self.visible_logs().count();
        // The level column is as wide as its longest word, so the space
        // after it equals the space before it.
        let level_width = ["ERROR", "DEBUG", "TRACE", "INFO", "WARN"]
            .iter()
            .map(|w| shaped_width(window, t.mono_font.clone(), w, 12., FontWeight::NORMAL))
            .fold(0., f32::max)
            .ceil();
        let lines = self.visible_logs().enumerate().map(|(i, l)| {
            let (level_color, level) = match l.level {
                log::Level::Error => (t.error, "ERROR"),
                log::Level::Warn => (t.warning, "WARN"),
                log::Level::Info => (t.accent_fg, "INFO"),
                log::Level::Debug => (t.fg_dim, "DEBUG"),
                log::Level::Trace => (t.fg_dim, "TRACE"),
            };
            div()
                .id(("log", i))
                .flex()
                .w_full()
                .gap(px(10.))
                .px(px(12.))
                .py(px(1.))
                .child(div().flex_none().text_color(t.fg_dim).child(l.time.clone()))
                .child(
                    div()
                        .flex_none()
                        .w(px(level_width))
                        .text_color(level_color)
                        .child(level),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(if l.level <= log::Level::Warn {
                            level_color
                        } else {
                            t.fg
                        })
                        .child(l.message.clone()),
                )
        });

        div()
            .flex_1()
            .min_h(px(160.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(2.))
                    .child(icon("terminal", 14., t.fg_dim))
                    .child(div().font_weight(FontWeight::BOLD).child(tr("Log")))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.))
                            .text_color(t.fg_dim)
                            .child(match visible {
                                0 => String::new(),
                                1 => tr("1 message").to_string(),
                                n => tf("{} messages", &[&n]),
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(t.fg_dim)
                            .child(tr("Verbose")),
                    )
                    .child(Switch::new("sw-verbose", self.verbose).on_toggle({
                        let l = cx.listener(|this, on: &bool, _, cx| {
                            this.verbose = *on;
                            this.log_scroll.scroll_to_bottom();
                            cx.notify();
                        });
                        move |on, w, cx| l(&on, w, cx)
                    }))
                    .child(
                        Button::new("log-copy")
                            .icon("edit-copy")
                            .tooltip(tr("Copy Log"))
                            .flat()
                            .disabled(visible == 0)
                            .on_click(cx.listener(|this, _, _, cx| this.copy_log(cx))),
                    )
                    .child(
                        Button::new("log-clear")
                            .icon("edit-clear")
                            .tooltip(tr("Clear Log"))
                            .flat()
                            .disabled(self.logs.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.logs.clear();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("log-view")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.view_bg)
                    .overflow_hidden()
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        this.log_hovered = *hovered;
                        cx.notify();
                    }))
                    .on_drag_move(cx.listener(
                        |this, e: &gpui::DragMoveEvent<ScrollbarDrag>, _, cx| {
                            this.drag_thumb(e, cx)
                        },
                    ))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.log_drag = None;
                            cx.notify();
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.log_drag = None;
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .id("log-scroll")
                            .size_full()
                            .py(px(8.))
                            .overflow_y_scroll()
                            .track_scroll(&self.log_scroll)
                            // Redraw the overlay scrollbars as the content moves.
                            .on_scroll_wheel(cx.listener(|_, _, _, cx| cx.notify()))
                            .font_family(t.mono_font.clone())
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .when(visible == 0, |d| {
                                d.flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(t.fg_dim)
                                    .font_family(t.font.clone())
                                    .child(tr("Nothing logged yet"))
                            })
                            .children(lines),
                    )
                    .children(scrollbar),
            )
    }

    /// GNOME-style overlay scrollbar on the right of the log: a thin thumb
    /// that appears while the pointer is over the log and can be dragged.
    fn log_scrollbar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = theme(cx).clone();
        if !(self.log_hovered || self.log_drag.is_some()) {
            return None;
        }
        let (top, height) = thumb_geometry(
            self.log_scroll.bounds().size.height.into(),
            self.log_scroll.max_offset().height.into(),
            self.log_scroll.offset().y.into(),
        )?;
        let color = alpha(t.fg, if self.log_drag.is_some() { 0.6 } else { 0.35 });
        Some(
            div()
                .id("log-thumb")
                .absolute()
                .right(px(2.))
                .top(px(top))
                .w(px(7.))
                .h(px(height))
                .rounded(px(9999.))
                .bg(color)
                .hover(|s| s.bg(alpha(t.fg, 0.55)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.log_drag = Some(ThumbDrag {
                            start_mouse: e.position.y,
                            start_offset: this.log_scroll.offset().y,
                        });
                        cx.notify();
                    }),
                )
                .on_drag(ScrollbarDrag, |_, _, _, cx| cx.new(|_| gpui::EmptyView))
                .into_any_element(),
        )
    }

    /// Scrolls the log while its scrollbar thumb is dragged.
    fn drag_thumb(&mut self, e: &gpui::DragMoveEvent<ScrollbarDrag>, cx: &mut Context<Self>) {
        let Some(drag) = self.log_drag else {
            return;
        };
        let viewport = f32::from(self.log_scroll.bounds().size.height);
        let max = f32::from(self.log_scroll.max_offset().height);
        let Some((_, height)) = thumb_geometry(viewport, max, 0.) else {
            return;
        };
        let track = viewport - 4. - height;
        if track <= 0. {
            return;
        }
        // The thumb travels `track` px for the whole `max` of content.
        let delta = f32::from(e.event.position.y - drag.start_mouse) * max / track;
        let mut offset = self.log_scroll.offset();
        offset.y = px((f32::from(drag.start_offset) - delta).clamp(-max, 0.));
        self.log_scroll.set_offset(offset);
        cx.notify();
    }

    fn render_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (menu, position) = self.menu?;
        let t = theme(cx).clone();

        let item = |id: (&'static str, usize),
                    title: String,
                    subtitle: Option<String>,
                    checked: bool,
                    on_click: MenuAction,
                    cx: &mut Context<Self>| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(8.))
                .min_h(px(28.))
                .px(px(8.))
                .py(px(3.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|s| s.bg(t.flat_hover))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .child(div().child(title))
                        .when_some(subtitle, |d, s| {
                            d.child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(14.))
                                    .text_color(t.fg_dim)
                                    .child(s),
                            )
                        }),
                )
                .child(
                    div()
                        .w(px(14.))
                        .when(checked, |d| d.child(icon("check", 14., t.accent_fg))),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    on_click(this, cx);
                    cx.notify();
                }))
                .into_any_element()
        };

        let separator = || {
            div()
                .my(px(4.))
                .mx(px(8.))
                .h(px(1.))
                .bg(t.border)
                .into_any_element()
        };

        // Check item that stays open, like a GTK popover-menu toggle.
        let check_item = |id: &'static str,
                          title: &'static str,
                          subtitle: Option<&'static str>,
                          checked: bool,
                          enabled: bool,
                          set: fn(&mut Self, bool),
                          cx: &mut Context<Self>| {
            let mark = div()
                .flex_none()
                .size(px(16.))
                .rounded(px(4.))
                .flex()
                .items_center()
                .justify_center()
                .when(checked, |d| {
                    d.bg(t.accent_bg).child(icon("check", 12., t.on_accent))
                })
                .when(!checked, |d| d.border_2().border_color(alpha(t.fg, 0.35)));
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(10.))
                .min_h(px(30.))
                .px(px(8.))
                .py(px(3.))
                .rounded(px(6.))
                .when(!enabled, |d| d.opacity(0.5))
                .when(enabled, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(t.flat_hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            set(this, !checked);
                            this.save_settings();
                            cx.notify();
                        }))
                })
                .child(mark)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(title)
                        .when_some(subtitle, |d, sub| {
                            d.child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(14.))
                                    .text_color(t.fg_dim)
                                    .child(sub),
                            )
                        }),
                )
                .into_any_element()
        };
        let heading = |text: &'static str| {
            div()
                .px(px(8.))
                .pt(px(6.))
                .pb(px(2.))
                .text_size(px(11.5))
                .font_weight(FontWeight::BOLD)
                .text_color(t.fg_dim)
                .child(text)
                .into_any_element()
        };

        let mut items: Vec<AnyElement> = vec![];
        match menu {
            Menu::FlashOptions => {
                let sdi_ok = self.sdi_supported();
                items.push(heading(tr("Before writing")));
                items.push(check_item(
                    "o-erase",
                    tr("Erase whole flash"),
                    None,
                    self.erase_before,
                    true,
                    |this, on| this.erase_before = on,
                    cx,
                ));
                items.push(separator());
                items.push(heading(tr("After writing")));
                items.push(check_item(
                    "o-verify",
                    tr("Verify"),
                    Some(tr("Read back and compare")),
                    self.verify,
                    true,
                    |this, on| this.verify = on,
                    cx,
                ));
                items.push(check_item(
                    "o-protect",
                    tr("Enable read protection"),
                    Some(tr("Closes debug access; Verify runs before it")),
                    self.protect_after,
                    true,
                    |this, on| this.protect_after = on,
                    cx,
                ));
                items.push(check_item(
                    "o-run",
                    tr("Reset and run"),
                    None,
                    self.run_after,
                    true,
                    |this, on| this.run_after = on,
                    cx,
                ));
                items.push(check_item(
                    "o-sdi",
                    tr("Enable SDI print"),
                    Some(if sdi_ok {
                        tr("printf via the probe's serial port")
                    } else {
                        tr("Needs a WCH-LinkE probe")
                    }),
                    self.sdi_print && self.run_after && sdi_ok,
                    sdi_ok && self.run_after,
                    |this, on| this.sdi_print = on,
                    cx,
                ));
                items.push(separator());
                items.push(heading(tr("Automatic flashing")));
                items.push(self.settle_picker(&t, cx));
                items.push(check_item(
                    "o-auto-same",
                    tr("Only chips like the first one"),
                    Some(tr("The first flashed chip sets the model of the batch")),
                    self.auto_same_chip,
                    true,
                    |this, on| this.auto_same_chip = on,
                    cx,
                ));
                items.push(check_item(
                    "o-auto-protected",
                    tr("Re-flash protected chips"),
                    Some(tr("Erases them first; otherwise they are skipped")),
                    self.auto_erase_protected,
                    true,
                    |this, on| this.auto_erase_protected = on,
                    cx,
                ));
                items.push(check_item(
                    "o-auto-sound",
                    tr("Sound signals"),
                    Some(tr("After every chip: done or error")),
                    self.auto_sound,
                    true,
                    |this, on| this.auto_sound = on,
                    cx,
                ));
                items.push(check_item(
                    "o-auto-report",
                    tr("Save a report"),
                    Some(tr("CSV: time, chip, UID, firmware, result")),
                    self.auto_report,
                    true,
                    |this, on| this.auto_report = on,
                    cx,
                ));
            }
            Menu::Probe => {
                // Details of the selected probe.
                if let Some(probe) = self.probe().cloned() {
                    items.extend(self.probe_details_menu(&probe, cx));
                    items.push(separator());
                }
                if self.probes.is_empty() {
                    items.push(
                        div()
                            .px(px(10.))
                            .py(px(8.))
                            .text_color(t.fg_dim)
                            .child(tr("No probes found"))
                            .into_any_element(),
                    );
                }
                if self.probes.len() > 1 {
                    items.push(heading(tr("Switch probe")));
                    for (i, p) in self.probes.clone().into_iter().enumerate() {
                        let sub = match (&p.details, p.mode) {
                            (_, ProbeMode::Dap) => tr("DAP mode").to_string(),
                            (Some(d), _) => d.variant.clone(),
                            _ => p.error.clone().unwrap_or_default(),
                        };
                        items.push(item(
                            ("m-probe", i),
                            p.label.clone(),
                            Some(sub),
                            i == self.probe_ix,
                            Box::new(move |this, _| {
                                if this.probe_ix != i {
                                    this.probe_ix = i;
                                    this.target = None;
                                    this.power_3v3 = false;
                                    this.power_5v = false;
                                }
                            }),
                            cx,
                        ));
                    }
                    items.push(separator());
                }
                items.push(item(
                    ("m-probe-rescan", 0),
                    tr("Search Again").into(),
                    Some("F5".into()),
                    false,
                    Box::new(|this, cx| this.refresh(cx)),
                    cx,
                ));
            }
            Menu::Speed => {
                for (i, (speed, label, sub)) in SPEEDS.iter().enumerate() {
                    let speed = *speed;
                    items.push(item(
                        ("m-speed", i),
                        tr(label).to_string(),
                        Some(sub.to_string()),
                        self.speed == speed,
                        Box::new(move |this, _| this.speed = speed),
                        cx,
                    ));
                }
            }
            Menu::Language => {
                let current = i18n::lang();
                for (i, lang) in Lang::ALL.into_iter().enumerate() {
                    items.push(item(
                        ("m-lang", i),
                        lang.name().to_string(),
                        None,
                        lang == current,
                        Box::new(move |this, cx| this.set_language(lang, cx)),
                        cx,
                    ));
                }
            }
            Menu::Recent => {
                let current = self.firmware.as_ref().map(|f| f.path.clone());
                for (i, path) in self.recent.iter().enumerate() {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let folder = path.parent().map(short_folder).unwrap_or_default();
                    let path = path.clone();
                    items.push(item(
                        ("m-recent", i),
                        name,
                        Some(folder),
                        current.as_ref() == Some(&path),
                        Box::new(move |this, cx| this.load_firmware(path.clone(), cx)),
                        cx,
                    ));
                }
                items.push(separator());
                items.push(item(
                    ("m-recent-clear", 0),
                    tr("Clear List").into(),
                    None,
                    false,
                    Box::new(|this, _| {
                        this.recent.clear();
                        crate::state::set_recent_firmware(&[]);
                    }),
                    cx,
                ));
            }
            Menu::Main => {
                items.push(item(
                    ("m-main", 0),
                    tr("Open Firmware…").into(),
                    Some("Ctrl+O".into()),
                    false,
                    Box::new(|this, cx| this.open_firmware(cx)),
                    cx,
                ));
                items.push(item(
                    ("m-main", 1),
                    tr("Search for Probes").into(),
                    Some("F5".into()),
                    false,
                    Box::new(|this, cx| this.refresh(cx)),
                    cx,
                ));
                items.push(item(
                    ("m-main", 7),
                    tr("Open Report Folder").into(),
                    Some(tr("Automatic flashing results (CSV)").into()),
                    false,
                    Box::new(|_, cx| {
                        if let Some(dir) = crate::state::reports_dir() {
                            let _ = std::fs::create_dir_all(&dir);
                            cx.open_url(&format!("file://{}", dir.display()));
                        }
                    }),
                    cx,
                ));
                items.push(separator());
                items.extend(self.udev_menu_items(&t));
                if !crate::udev::rule_installed() {
                    items.push(item(
                        ("m-main", 5),
                        tr("Install USB access rule…").into(),
                        None,
                        false,
                        Box::new(|this, cx| this.install_udev(cx)),
                        cx,
                    ));
                } else {
                    items.push(item(
                        ("m-main", 6),
                        tr("Remove USB access rule…").into(),
                        None,
                        false,
                        Box::new(|this, _| {
                            this.dialog = Some(Dialog::Confirm(Confirm::RemoveRules))
                        }),
                        cx,
                    ));
                }
                items.push(separator());
                items.push(item(
                    ("m-main", 2),
                    tr("wlink on GitHub").into(),
                    None,
                    false,
                    Box::new(|_, cx| cx.open_url("https://github.com/ch32-rs/wlink")),
                    cx,
                ));
                items.push(item(
                    ("m-main", 3),
                    tr("About TuxWLink").into(),
                    None,
                    false,
                    Box::new(|this, _| this.dialog = Some(Dialog::About)),
                    cx,
                ));
                items.push(item(
                    ("m-main", 4),
                    tr("Quit").into(),
                    Some("Ctrl+Q".into()),
                    false,
                    Box::new(|_, cx| cx.quit()),
                    cx,
                ));
            }
        }

        let width = match menu {
            Menu::Main => 260.,
            Menu::FlashOptions => 300.,
            Menu::Probe => 300.,
            Menu::Recent => 320.,
            Menu::Language => 170.,
            _ => 230.,
        };
        let popover = div()
            .id("popover")
            .occlude()
            .w(px(width))
            .max_h(px(if menu == Menu::FlashOptions {
                450.
            } else {
                360.
            }))
            .overflow_y_scroll()
            .p(px(4.))
            .flex()
            .flex_col()
            .rounded(px(10.))
            .bg(t.popover_bg)
            .text_color(t.fg)
            .text_size(px(13.5))
            .border_1()
            .border_color(t.border)
            .shadow(popover_shadow(&t))
            // Items keep their height; a long popover scrolls instead.
            .children(items.into_iter().map(|item| div().flex_none().child(item)));

        let (corner, offset) = match menu {
            // The options popover opens upwards, above the gear button.
            Menu::FlashOptions => (gpui::Corner::BottomRight, point(px(18.), px(-26.))),
            // The language button is at the left edge.
            Menu::Language => (gpui::Corner::TopLeft, point(px(-20.), px(16.))),
            _ => (gpui::Corner::TopRight, point(px(0.), px(14.))),
        };
        Some(
            deferred(
                div()
                    .id("menu-layer")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.menu = None;
                            cx.notify();
                        }),
                    )
                    .child(
                        anchored()
                            .position(position + offset)
                            .anchor(corner)
                            .snap_to_window_with_margin(px(8.))
                            .child(
                                div()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .child(popover),
                            ),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// Probe block for the Probe popover: model, firmware, selector, mode
    /// switch and power output.
    fn probe_details_menu(&self, probe: &ProbeEntry, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = theme(cx).clone();
        let busy = self.is_busy();
        let kind = self.busy.as_ref().map(|b| b.kind);
        let rv = probe.mode == ProbeMode::Rv;
        let details = probe.details.clone();

        let kv = |key: &'static str, value: String, mono: bool| {
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .min_h(px(26.))
                .px(px(8.))
                .child(div().flex_none().text_color(t.fg_dim).child(key))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .justify_end()
                        .when(mono, |d| {
                            d.font_family(t.mono_font.clone()).text_size(px(12.))
                        })
                        .child(div().truncate().child(value)),
                )
                .into_any_element()
        };
        let line = |label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .min_h(px(34.))
                .px(px(8.))
                .child(div().flex_1().child(label))
        };

        let mut rows = vec![];
        if probe.no_access {
            rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .m(px(4.))
                    .p(px(8.))
                    .rounded(px(8.))
                    .bg(alpha(t.warning, 0.14))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(12.5))
                            .child(icon("dialog-warning", 14., t.warning))
                            .child(
                                div()
                                    .flex_1()
                                    .child(tr("No USB access — udev rule missing")),
                            ),
                    )
                    .child(
                        div().flex().justify_end().child(
                            Button::new("pm-rules")
                                .suggested()
                                .label(tr("Install Rules…"))
                                .loading(kind == Some(JobKind::InstallRules))
                                .disabled(busy)
                                .on_click(cx.listener(|this, _, _, cx| this.install_udev(cx))),
                        ),
                    )
                    .into_any_element(),
            );
        }
        let model = details
            .as_ref()
            .map(|d| d.variant.clone())
            .unwrap_or_else(|| {
                if rv {
                    tr("Unknown").into()
                } else {
                    tr("Not readable in DAP mode").into()
                }
            });
        rows.push(kv(tr("Model"), model, false));
        if let Some(d) = &details {
            rows.push(kv(tr("Firmware"), d.firmware.clone(), false));
        }
        rows.push(kv(tr("USB selector"), probe.selector.clone(), true));

        let can_switch = !rv || details.as_ref().is_some_and(|d| d.supports_mode_switch);
        rows.push(
            line(tr("Mode"))
                .child(tag(
                    if rv { "RV" } else { "DAP" },
                    if rv { t.accent_fg } else { t.warning },
                ))
                .child(
                    Button::new("pm-switch")
                        .icon("swap")
                        .label(if rv { tr("To DAP") } else { tr("To RV") })
                        .disabled(busy || !can_switch || probe.no_access)
                        .loading(kind == Some(JobKind::ModeSwitch))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.menu = None;
                            this.dialog = Some(Dialog::Confirm(Confirm::ModeSwitch { to_dap: rv }));
                            cx.notify();
                        })),
                )
                .into_any_element(),
        );

        let power_ok = rv && details.as_ref().is_some_and(|d| d.supports_power);
        rows.push(
            line(tr("Power"))
                .when(!power_ok, |d| d.opacity(0.55))
                .child(div().text_size(px(12.)).text_color(t.fg_dim).child("3.3 V"))
                .child(
                    Switch::new("pm-3v3", self.power_3v3)
                        .disabled(!power_ok || busy)
                        .on_toggle(self.power_toggle(false, cx)),
                )
                .child(
                    div()
                        .ml(px(4.))
                        .text_size(px(12.))
                        .text_color(t.fg_dim)
                        .child("5 V"),
                )
                .child(
                    Switch::new("pm-5v", self.power_5v)
                        .disabled(!power_ok || busy)
                        .on_toggle(self.power_toggle(true, cx)),
                )
                .into_any_element(),
        );
        rows
    }

    /// "Connect delay" of automatic flashing: a row of choices in the flash
    /// options popover (the popover stays open).
    /// How the erase dialog erases: one radio row per method.
    fn erase_method_choice(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let rows = ERASE_METHODS
            .iter()
            .enumerate()
            .map(|(i, &(method, label, sub))| {
                let on = method == self.erase_method;
                let radio = div()
                    .flex_none()
                    .size(px(16.))
                    .rounded(px(9999.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(on, |d| d.bg(t.accent_bg))
                    .when(!on, |d| d.border_2().border_color(t.border))
                    .when(on, |d| {
                        d.child(div().size(px(6.)).rounded(px(9999.)).bg(t.on_accent))
                    });
                div()
                    .id(("dlg-erase-method", i))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(t.button_bg))
                    .hover(|s| s.bg(t.button_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.erase_method = method;
                        cx.notify();
                    }))
                    .child(radio)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(div().text_color(t.fg).child(tr(label)))
                            .child(div().text_size(px(12.)).text_color(t.fg_dim).child(tr(sub))),
                    )
            });
        div()
            .w_full()
            .mt(px(6.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .children(rows)
            .into_any_element()
    }

    fn settle_picker(&self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let comma = !matches!(i18n::lang(), Lang::En | Lang::Zh);
        let choices = SETTLE_CHOICES.iter().map(|&ms| {
            let on = ms == self.auto_settle_ms;
            let mut secs = format!("{}", ms as f64 / 1000.);
            if comma {
                secs = secs.replace('.', ",");
            }
            div()
                .id(("o-settle", ms as usize))
                .flex()
                .items_center()
                .h(px(22.))
                .px(px(8.))
                .rounded(px(5.))
                .text_size(px(12.))
                .font_weight(FontWeight::BOLD)
                .when(on, |d| d.bg(t.accent_bg).text_color(t.on_accent))
                .when(!on, |d| {
                    d.bg(t.button_bg)
                        .cursor_pointer()
                        .hover(|s| s.bg(t.button_hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.auto_settle_ms = ms;
                            this.save_settings();
                            cx.notify();
                        }))
                })
                .child(tf("{} s", &[&secs]))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .px(px(8.))
            .py(px(4.))
            .child(div().child(tr("Connect delay")))
            .child(
                div()
                    .text_size(px(11.5))
                    .line_height(px(14.))
                    .text_color(t.fg_dim)
                    .child(tr("A chip must answer this long before it is flashed")),
            )
            .child(div().flex().gap(px(4.)).pt(px(2.)).children(choices))
            .into_any_element()
    }

    /// Main menu: whether a udev rule gives this user access to the probes.
    fn udev_menu_items(&self, t: &Theme) -> Vec<AnyElement> {
        let own = crate::udev::rule_installed();
        let covering = crate::udev::covering_file();
        let (state, file) = match (&covering, own) {
            (Some(path), true) if path.as_path() == Path::new(crate::udev::RULE_FILE) => (
                tr("USB access rule: installed"),
                crate::udev::RULE_FILE.to_string(),
            ),
            (Some(path), _) => (
                tr("USB access granted by another rule"),
                path.display().to_string(),
            ),
            (None, true) => (
                tr("USB access rule: incomplete"),
                crate::udev::RULE_FILE.to_string(),
            ),
            (None, false) => (
                tr("USB access rule: not installed"),
                crate::udev::RULE_FILE.to_string(),
            ),
        };
        let ok = covering.is_some();
        vec![
            div()
                .px(px(8.))
                .py(px(4.))
                .flex()
                .gap(px(8.))
                .child(
                    icon(
                        if ok { "dialog-ok" } else { "dialog-warning" },
                        14.,
                        if ok { t.success } else { t.warning },
                    )
                    .mt(px(2.)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(div().font_weight(FontWeight::BOLD).child(state))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(14.))
                                .text_color(t.fg_dim)
                                .child(file),
                        ),
                )
                .into_any_element(),
        ]
    }

    fn render_dialog(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.dialog.as_ref()?;
        let t = theme(cx).clone();
        let wide = matches!(dialog, Dialog::RootFailed { .. });

        let card = match dialog {
            Dialog::Confirm(what) => {
                let what = *what;
                let (heading, body, confirm, destructive) = match what {
                    Confirm::RemoveRules => (
                        tr("Remove the USB Access Rule?"),
                        tr("The rule file will be deleted. Then only root can open the probe. The system asks for the administrator password."),
                        tr("Remove"),
                        true,
                    ),
                    Confirm::Erase => (
                        tr("Erase Code Flash?"),
                        tr("The firmware on the target will be removed. This cannot be undone."),
                        tr("Erase"),
                        true,
                    ),
                    Confirm::Protect => (
                        tr("Enable Read Protection?"),
                        tr("The flash can no longer be read through the debug interface. Removing protection later erases the whole chip."),
                        tr("Protect"),
                        true,
                    ),
                    Confirm::Unprotect => (
                        tr("Remove Read Protection?"),
                        tr("On a protected chip this mass-erases the code flash."),
                        tr("Unprotect"),
                        true,
                    ),
                    Confirm::ModeSwitch { to_dap: true } => (
                        tr("Switch to DAP Mode?"),
                        tr("The probe re-enumerates as CMSIS-DAP for ARM targets and can no longer flash RISC-V chips until switched back."),
                        tr("Switch"),
                        false,
                    ),
                    Confirm::ModeSwitch { to_dap: false } => (
                        tr("Switch to RV Mode?"),
                        tr("The probe re-enumerates as WCH-Link RV, used for RISC-V targets."),
                        tr("Switch"),
                        false,
                    ),
                };
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.))
                    .child(div().text_size(px(20.)).font_weight(FontWeight::BOLD).text_center().child(heading))
                    .child(div().text_center().text_color(t.fg_dim).child(body))
                    .when(what == Confirm::Erase, |d| d.child(self.erase_method_choice(&t, cx)))
                    .child(
                        div()
                            .w_full()
                            .mt(px(14.))
                            .flex()
                            .gap(px(12.))
                            .child(
                                Button::new("dlg-cancel")
                                    .label(tr("Cancel"))
                                    .wide()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.dialog = None;
                                        cx.notify();
                                    })),
                            )
                            .child({
                                let b = Button::new("dlg-ok").label(confirm).wide().on_click(
                                    cx.listener(move |this, _, _, cx| this.confirmed(what, cx)),
                                );
                                if destructive { b.destructive() } else { b.suggested() }
                            }),
                    )
            }
            Dialog::UdevOffer(missing) => {
                let devices = missing.iter().map(|&p| {
                    div()
                        .text_color(t.fg)
                        .child(format!("• {}", crate::udev::describe(p)))
                });
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.))
                    .child(icon("dialog-warning", 40., t.warning))
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::BOLD)
                            .text_center()
                            .child(tr("USB Access Is Not Set Up")),
                    )
                    .child(
                        div()
                            .text_center()
                            .text_color(t.fg_dim)
                            .child(tr("No udev rule gives this user access to:")),
                    )
                    .child(div().flex().flex_col().items_center().children(devices))
                    .child(
                        div()
                            .text_center()
                            .text_color(t.fg_dim)
                            .child(tf(
                                "Without it the probe cannot be opened. Install the rule {}? The system asks for the administrator password.",
                                &[&crate::udev::RULE_FILE],
                            )),
                    )
                    .child(
                        div()
                            .w_full()
                            .mt(px(14.))
                            .flex()
                            .gap(px(12.))
                            .child(
                                Button::new("udev-later")
                                    .label(tr("Not Now"))
                                    .wide()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.dialog = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("udev-install")
                                    .label(tr("Install"))
                                    .suggested()
                                    .wide()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.dialog = None;
                                        this.install_udev(cx);
                                        cx.notify();
                                    })),
                            ),
                    )
            }
            Dialog::RootFailed { remove, error } => {
                let remove = *remove;
                let commands = if remove {
                    crate::udev::manual_remove_commands()
                } else {
                    crate::udev::manual_install_commands()
                };
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.))
                    .child(icon("dialog-error", 40., t.error))
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::BOLD)
                            .text_center()
                            .child(if remove {
                                tr("The udev Rule Was Not Removed")
                            } else {
                                tr("The udev Rule Was Not Installed")
                            }),
                    )
                    .child(div().text_center().text_color(t.fg_dim).child(error.clone()))
                    .child(div().w_full().text_color(t.fg_dim).child(if remove {
                        tr("Remove it in a terminal with these commands:")
                    } else {
                        tr("Install it in a terminal with these commands:")
                    }))
                    .child(
                        div()
                            .w_full()
                            .p(px(8.))
                            .rounded(px(6.))
                            .bg(t.view_bg)
                            .border_1()
                            .border_color(t.border)
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .line_height(px(15.))
                            .children(commands.lines().map(|l| div().child(l.to_string()))),
                    )
                    .child(
                        div()
                            .w_full()
                            .mt(px(14.))
                            .flex()
                            .gap(px(12.))
                            .child(
                                Button::new("root-copy")
                                    .icon("edit-copy")
                                    .label(tr("Copy Commands"))
                                    .wide()
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            commands.clone(),
                                        ));
                                        log::info!(target: "tuxwlink", "{}", tr("Command copied — run it in a terminal"));
                                    })),
                            )
                            .child(
                                Button::new("root-close")
                                    .label(tr("Close"))
                                    .wide()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.dialog = None;
                                        cx.notify();
                                    })),
                            ),
                    )
            }
            Dialog::About => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .size(px(96.))
                        .rounded(px(22.))
                        .bg(gpui::linear_gradient(
                            160.,
                            gpui::linear_color_stop(gpui::rgb(0x62a0ea), 0.0),
                            gpui::linear_color_stop(gpui::rgb(0x1c71d8), 1.0),
                        ))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon("app-icon", 64., gpui::white())),
                )
                .child(div().mt(px(10.)).text_size(px(22.)).font_weight(FontWeight::EXTRA_BOLD).child("TuxWLink"))
                .child(div().text_color(t.fg_dim).child(tr("A GNOME-style front end for wlink")))
                .child(
                    div()
                        .mt(px(6.))
                        .px(px(10.))
                        .py(px(2.))
                        .rounded(px(9999.))
                        .bg(alpha(t.accent_bg, 0.15))
                        .text_color(t.accent_fg)
                        .text_size(px(13.))
                        .font_weight(FontWeight::BOLD)
                        .child(env!("CARGO_PKG_VERSION")),
                )
                .child(
                    div()
                        .mt(px(10.))
                        .text_center()
                        .text_size(px(13.))
                        .text_color(t.fg_dim)
                        .child(tr("Flashing is done by the wlink library from the ch32-rs project. Built with GPUI.")),
                )
                .child(
                    div()
                        .w_full()
                        .mt(px(16.))
                        .flex()
                        .gap(px(12.))
                        .child(
                            Button::new("about-web")
                                .label("wlink Website")
                                .wide()
                                .on_click(|_, _, cx| cx.open_url("https://github.com/ch32-rs/wlink")),
                        )
                        .child(
                            Button::new("about-close")
                                .label(tr("Close"))
                                .wide()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.dialog = None;
                                    cx.notify();
                                })),
                        ),
                ),
        };

        Some(
            deferred(
                div()
                    .id("dialog-scrim")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(t.scrim)
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(24.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.dialog = None;
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .id("dialog")
                            .w(px(if wide { 460. } else { 340. }))
                            .p(px(20.))
                            .rounded(px(16.))
                            .bg(t.dialog_bg)
                            .text_color(t.fg)
                            .shadow(popover_shadow(&t))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(card),
                    ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_address, thumb_geometry};

    #[test]
    fn parses_hex_addresses() {
        assert_eq!(parse_address(""), Ok(None));
        assert_eq!(parse_address("  "), Ok(None));
        assert_eq!(parse_address("0x08000000"), Ok(Some(0x0800_0000)));
        assert_eq!(parse_address("0X1000"), Ok(Some(0x1000)));
        assert_eq!(parse_address("8000"), Ok(Some(0x8000)));
        assert!(parse_address("0x").is_err());
        assert!(parse_address("0x1_0000_0000").is_err());
        assert!(parse_address("123456789").is_err());
    }

    #[test]
    fn scrollbar_thumb_tracks_offset() {
        // Nothing to scroll: no thumb.
        assert_eq!(thumb_geometry(200., 0., 0.), None);
        // Content twice the viewport: half-length thumb, at the top…
        let (start, len) = thumb_geometry(200., 200., 0.).unwrap();
        assert_eq!((start, len), (2., 98.));
        // …and flush with the end when scrolled fully.
        let (start, len) = thumb_geometry(200., 200., -200.).unwrap();
        assert_eq!(start + len, 198.);
        // Very long content keeps a grabbable minimum length.
        assert_eq!(thumb_geometry(200., 100_000., 0.).unwrap().1, 24.);
    }
}

/// A folder for a menu subtitle: the home folder as `~`, a long path cut
/// at the front so that its end (the nearest folders) stays readable.
fn short_folder(folder: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let text = match home.as_deref().and_then(|h| folder.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => folder.display().to_string(),
    };
    const MAX: usize = 44;
    let count = text.chars().count();
    if count <= MAX {
        text
    } else {
        let tail: String = text.chars().skip(count - (MAX - 1)).collect();
        format!("…{tail}")
    }
}
