//! Main window: state, event handling and rendering.

use std::{path::PathBuf, time::Duration};

use futures::{StreamExt as _, channel::mpsc::UnboundedReceiver};
use gpui::{
    AnyElement, App, ClickEvent, Context, CursorStyle, Decorations, Entity, ExternalPaths,
    FocusHandle, Focusable, FontWeight, HitboxBehavior, KeyBinding, MouseButton, PathPromptOptions,
    Pixels, Point, ResizeEdge, ScrollHandle, Size, Task, Window, actions, anchored, canvas,
    deferred, div, point, prelude::*, px,
};
use wlink::{
    RiscvChip,
    commands::{Speed, control::SetPower},
    probe::ProbeMode,
};

use crate::{
    events::{AppEvent, LogLine},
    i18n::{self, Lang, t as tr, tf},
    input::Entry,
    theme::{Theme, alpha},
    widgets::{
        Button, Row, Switch, any, boxed_list, icon, popover_shadow, progress_bar, prop, tag, theme,
    },
    worker::{self, Conn, EraseMethod, FirmwareSummary, FlashOptions, Job, ProbeEntry, TargetInfo},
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
const CHIPS: &[(RiscvChip, &str)] = &[
    (RiscvChip::CH32V003, "CH32V003"),
    (RiscvChip::CH32V00X, "CH32V002/4/5/6/7, CH32M007"),
    (RiscvChip::CH32V103, "CH32V103"),
    (RiscvChip::CH32V20X, "CH32V203/208"),
    (RiscvChip::CH32V205, "CH32V205 (QingKe V3B)"),
    (RiscvChip::CH32V30X, "CH32V303/305/307"),
    (RiscvChip::CH32V317, "CH32V317"),
    (RiscvChip::CH32V4X7, "CH32V407/467"),
    (RiscvChip::CH32X035, "CH32X033/035"),
    (RiscvChip::CH32X3X5, "CH32X305/315"),
    (RiscvChip::CH32L103, "CH32L103"),
    (RiscvChip::CH32H41X, "CH32H415/416/417"),
    (RiscvChip::CH32M030, "CH32M030"),
    (RiscvChip::CH641, "CH641"),
    (RiscvChip::CH643, "CH643"),
    (RiscvChip::CH645, "CH645/653"),
    (RiscvChip::CH564, "CH564"),
    (RiscvChip::CH56X, "CH565/569"),
    (RiscvChip::CH57X, "CH571/573"),
    (RiscvChip::CH570, "CH570/572"),
    (RiscvChip::CH582, "CH581/582/583"),
    (RiscvChip::CH585, "CH584/585"),
    (RiscvChip::CH586, "CH586/587"),
    (RiscvChip::CH59X, "CH591/592"),
    (RiscvChip::CH8571, "CH8571"),
];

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
    Chip,
    Speed,
    EraseMethod,
    Main,
    /// Interface language (button at the left of the header bar).
    Language,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Confirm {
    Erase,
    Protect,
    Unprotect,
    ModeSwitch { to_dap: bool },
}

enum Dialog {
    Confirm(Confirm),
    About,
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
    chip: Option<RiscvChip>,
    speed: Speed,
    target: Option<TargetInfo>,
    firmware: Option<FirmwareSummary>,
    address: Entity<Entry>,
    erase_before: bool,
    verify: bool,
    run_after: bool,
    sdi_print: bool,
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

        let mut this = Self {
            focus: cx.focus_handle(),
            probes: vec![],
            probe_ix: 0,
            chip: None,
            speed: Speed::High,
            target: None,
            firmware: None,
            address,
            erase_before: false,
            verify: false,
            run_after: true,
            sdi_print: false,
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
            dialog: None,
            _tasks: vec![pump, hotplug],
        };
        log::info!(target: "tuxwlink", "{}", tf("TuxWLink {} started", &[&env!("CARGO_PKG_VERSION")]));
        this.start(Job::Scan, JobKind::SilentScan, tr("Scanning probes"), cx);
        window.focus(&this.focus);
        this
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
            chip: self.chip,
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
            }
            AppEvent::Target(info) => self.target = Some(info),
            AppEvent::Progress { label, fraction } => {
                if let Some(busy) = &mut self.busy {
                    busy.label = label;
                    busy.fraction = fraction;
                }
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
                self.firmware = Some(summary);
                self.last_flash = None;
            }
            Err(e) => {
                log::error!(target: "tuxwlink", "{e:#}");
            }
        }
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.start(Job::Scan, JobKind::Scan, tr("Scanning probes"), cx);
    }

    fn flash_now(&mut self, cx: &mut Context<Self>) {
        let Some(fw) = self.firmware.clone() else {
            log::info!(target: "tuxwlink", "{}", tr("Open a firmware file first"));
            return;
        };
        let Some(conn) = self.conn() else {
            log::error!(target: "tuxwlink", "{}", tr("No usable WCH-Link in RV mode"));
            return;
        };
        let address = if fw.is_binary() {
            match parse_address(self.address.read(cx).text()) {
                Ok(a) => a,
                Err(e) => {
                    log::error!(target: "tuxwlink", "{e}");
                    return;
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
        };
        self.start(Job::Flash(conn, opts), JobKind::Flash, tr("Preparing"), cx);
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
            Confirm::Erase => {
                let method = self.erase_method;
                // Special erases need a family: fall back to the detected one.
                let detected = self.target.as_ref().map(|t| t.family);
                let chip = self.chip.or(detected);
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
        let t = theme(cx).clone();
        let busy = self.is_busy();
        let flashing = matches!(self.busy.as_ref().map(|b| b.kind), Some(JobKind::Flash));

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
                    .child(
                        Button::new("fw-clear")
                            .icon("window-close")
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
        let chip_value = match self.chip {
            Some(c) => format!("{c:?}"),
            None => tr("Auto").into(),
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
                .suffix(picker("pick-chip", "chip", chip_value, Menu::Chip))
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
        let (label, percent, fraction, active) = match (job, self.last_flash.clone()) {
            // Every visible job (flash, detect, erase, reset …) reports here.
            (Some(b), _) => (
                div().text_color(t.fg_dim).child(b.label.clone()),
                Some(b.fraction),
                b.fraction,
                true,
            ),
            // Idle after a flash: its result; a full bar if it succeeded.
            (None, Some((ok, msg))) => {
                let color = if ok { t.success } else { t.error };
                (
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_color(color)
                        .child(icon(
                            if ok { "dialog-ok" } else { "dialog-error" },
                            12.,
                            color,
                        ))
                        .child(div().min_w_0().truncate().child(msg)),
                    ok.then_some(1.),
                    if ok { 1. } else { 0. },
                    false,
                )
            }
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
                    .child(
                        Button::new("flash-options")
                            .pill_icon()
                            .icon("emblem-system")
                            .toggled(menu == Some(Menu::FlashOptions))
                            .disabled(flashing)
                            .on_click(cx.listener(|this, e, _, cx| {
                                this.open_menu(Menu::FlashOptions, e, cx)
                            })),
                    ),
            )
            .child(status);

        let log = self.render_log(cx);
        Self::page_scaffold(
            div()
                .flex()
                .flex_col()
                .gap(px(16.))
                .children(self.render_access_banner(cx))
                .child(firmware)
                .child(connection)
                .child(self.render_chip_block(maint_icons, cx))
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
                                    worker::udev_install_command(),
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
                                this.start(
                                    Job::InstallUdevRules,
                                    JobKind::InstallRules,
                                    tr("Installing udev rules"),
                                    cx,
                                )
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
        let mut rows = dim(self.target_rows(cx), connected);
        rows.extend(dim(self.maintenance_rows(maint_icons, cx), ready));
        boxed_list(cx, rows)
    }

    fn target_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = theme(cx).clone();
        let kind = self.busy.as_ref().map(|b| b.kind);
        let connected = self.rv_probe().is_some();
        let usable = connected && !self.is_busy();
        let detect_button = Button::new("detect")
            .icon("chip")
            .label(if self.target.is_some() {
                tr("Detect Again")
            } else {
                tr("Detect")
            })
            .loading(kind == Some(JobKind::Detect))
            .disabled(!usable)
            .on_click(cx.listener(|this, _, _, cx| {
                this.with_conn(cx, |c| (Job::Detect(c), JobKind::Detect, tr("Detecting")))
            }));
        match &self.target {
            None => vec![any(Row::new("tg-none", tr("Not detected yet"))
                .icon("chip")
                .subtitle(tr("Wire SWDIO/SWCLK (or SDI) and press Detect"))
                .suffix(detect_button))],
            Some(target) => {
                let chip = match &target.chip_name {
                    Some(name) => format!("{name} ({:?})", target.family),
                    None => format!("{:?}", target.family),
                };
                let mut rows = vec![
                    any(prop(
                        cx,
                        "tg-chip",
                        tr("Chip"),
                        chip,
                        false,
                        Some(any(detect_button)),
                    )),
                    any(prop(
                        cx,
                        "tg-id",
                        tr("Chip ID"),
                        format!("0x{:08x}", target.chip_id),
                        true,
                        None,
                    )),
                ];
                if let Some(kb) = target.flash_kb {
                    rows.push(any(prop(
                        cx,
                        "tg-flash",
                        tr("Flash size"),
                        format!("{kb} KiB"),
                        false,
                        None,
                    )));
                }
                if let Some(uid) = target.uid.clone() {
                    let copy = uid.clone();
                    let button = Button::new("tg-uid-copy")
                        .icon("edit-copy")
                        .flat()
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()));
                            log::info!(target: "tuxwlink", "{}", tr("Unique ID copied"));
                        }));
                    rows.push(any(prop(cx, "tg-uid", "UID", uid, true, Some(any(button)))));
                }
                if let Some(protected) = target.read_protected {
                    rows.push(any(Row::new("tg-rdp", "Read protection").suffix(
                        if protected {
                            tag(tr("Protected"), t.warning)
                        } else {
                            tag(tr("Off"), t.success)
                        },
                    )));
                }
                rows
            }
        }
    }

    /// Reset / erase / read-protection actions; inert until a usable probe
    /// is connected and Detect has identified the chip.
    /// Labels of the maintenance row, from the first to drop.
    fn maintenance_labels() -> [&'static str; 4] {
        [tr("Reset"), tr("Unlock…"), tr("Lock…"), tr("Erase…")]
    }

    fn erase_method_label(&self) -> &'static str {
        match self.erase_method {
            EraseMethod::Default => "SWD",
            EraseMethod::PowerOff => tr("Power cycle"),
            EraseMethod::PinRst => tr("RST pin"),
        }
    }

    /// How many maintenance buttons lose their label (0–4, in the order of
    /// `maintenance_labels`, Unlock and Lock together) so that the row fits
    /// the window: longer translations need more room than English.
    fn maintenance_icon_level(&self, window: &Window, cx: &mut Context<Self>) -> u8 {
        let t = theme(cx).clone();
        let measure = |text: &str, size: f32, weight: FontWeight| {
            let mut style = window.text_style();
            style.font_family = t.font.clone();
            style.font_weight = weight;
            let run = style.to_run(text.len());
            f32::from(
                window
                    .text_system()
                    .shape_line(text.to_string().into(), px(size), &[run], None)
                    .width,
            )
        };
        let inset = match window.window_decorations() {
            Decorations::Client { tiling } if !tiling.is_tiled() => f32::from(CSD_INSET),
            _ => 0.,
        };
        // Page padding 12 + list border 1 on each side, at most the page width.
        let available = (f32::from(window.viewport_size().width) - 2. * inset - 24.).min(560.) - 2.;
        // Row padding, five gaps and the erase-method picker.
        let fixed =
            24. + 5. * 6. + measure(self.erase_method_label(), 12.5, FontWeight::NORMAL) + 33.;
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
                    .map(|i| if icon_only(i) { 28. } else { labelled[i] })
                    .sum::<f32>()
        };
        (0..3).find(|&l| width(l) <= available).unwrap_or(3)
    }

    fn maintenance_rows(&self, icons: u8, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = theme(cx).clone();
        let kind = self.busy.as_ref().map(|b| b.kind);
        let menu = self.menu.map(|(m, _)| m);
        let connected = self.rv_probe().is_some();
        // Only offered once Detect has identified the chip on this probe.
        let ready = connected && self.target.is_some();
        let usable = ready && !self.is_busy();
        let short_method = self.erase_method_label();
        let [reset_l, unlock_l, lock_l, erase_l] = Self::maintenance_labels();
        let label =
            |b: Button, text: &'static str, keep: bool| if keep { b.label(text) } else { b };
        let method_open = menu == Some(Menu::EraseMethod);
        // Erase method picker, styled like the Connection pickers.
        let method_picker = div()
            .id("mt-method")
            .flex_none()
            .flex()
            .items_center()
            .gap(px(5.))
            .h(px(28.))
            .px(px(8.))
            .rounded(px(6.))
            .text_size(px(12.5))
            .text_color(t.fg_dim)
            .bg(if method_open {
                t.button_active
            } else {
                t.button_bg
            })
            .child(short_method)
            .child(icon("pan-down", 12., t.fg).when(method_open, |s| {
                s.with_transformation(gpui::Transformation::rotate(gpui::percentage(0.5)))
            }))
            .when(ready, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(t.button_hover))
                    .on_click(cx.listener(|this, e, _, cx| {
                        cx.stop_propagation();
                        this.open_menu(Menu::EraseMethod, e, cx)
                    }))
            });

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
                    .map(|b| label(b, reset_l, icons < 1))
                    .loading(kind == Some(JobKind::Reset))
                    .disabled(!usable)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.with_conn(cx, |c| (Job::Reset(c), JobKind::Reset, tr("Resetting")))
                    })),
            )
            .child(
                Button::new("mt-unprotect")
                    .shrink()
                    .icon("unlock")
                    .map(|b| label(b, unlock_l, icons < 2))
                    .disabled(!usable)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dialog = Some(Dialog::Confirm(Confirm::Unprotect));
                        cx.notify();
                    })),
            )
            .child(
                Button::new("mt-protect-btn")
                    .shrink()
                    .icon("lock")
                    .map(|b| label(b, lock_l, icons < 2))
                    .loading(kind == Some(JobKind::Protect))
                    .disabled(!usable)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.dialog = Some(Dialog::Confirm(Confirm::Protect));
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .child(method_picker)
            .child(
                Button::new("mt-erase-btn")
                    .shrink()
                    .destructive()
                    .icon("edit-clear")
                    .map(|b| label(b, erase_l, icons < 3))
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
    fn render_log(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = theme(cx).clone();
        let scrollbar = self.log_scrollbar(cx);
        let visible = self.visible_logs().count();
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
                        .w(px(44.))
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
                            .flat()
                            .disabled(visible == 0)
                            .on_click(cx.listener(|this, _, _, cx| this.copy_log(cx))),
                    )
                    .child(
                        Button::new("log-clear")
                            .icon("edit-clear")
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
                            cx.notify();
                        }))
                })
                .child(mark)
                .child(div().flex().flex_col().flex_1().child(title).when_some(
                    subtitle,
                    |d, sub| {
                        d.child(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(14.))
                                .text_color(t.fg_dim)
                                .child(sub),
                        )
                    },
                ))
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
            Menu::Chip => {
                items.push(item(
                    ("m-chip-auto", 0),
                    tr("Auto-detect").into(),
                    Some(tr("Use whatever the target reports").into()),
                    self.chip.is_none(),
                    Box::new(|this, _| this.chip = None),
                    cx,
                ));
                items.push(separator());
                for (i, (chip, label)) in CHIPS.iter().enumerate() {
                    let chip = *chip;
                    items.push(item(
                        ("m-chip", i),
                        label.to_string(),
                        None,
                        self.chip == Some(chip),
                        Box::new(move |this, _| this.chip = Some(chip)),
                        cx,
                    ));
                }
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
            Menu::EraseMethod => {
                for (i, (m, label, sub)) in ERASE_METHODS.iter().enumerate() {
                    let m = *m;
                    items.push(item(
                        ("m-erase", i),
                        tr(label).to_string(),
                        Some(tr(sub).to_string()),
                        self.erase_method == m,
                        Box::new(move |this, _| this.erase_method = m),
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
            Menu::Main => 220.,
            Menu::Chip => 250.,
            Menu::FlashOptions => 240.,
            Menu::Probe => 300.,
            Menu::Language => 170.,
            _ => 230.,
        };
        let popover = div()
            .id("popover")
            .occlude()
            .w(px(width))
            .max_h(px(360.))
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
            .children(items);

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
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.start(
                                        Job::InstallUdevRules,
                                        JobKind::InstallRules,
                                        tr("Installing udev rules"),
                                        cx,
                                    )
                                })),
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

    fn render_dialog(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.dialog.as_ref()?;
        let t = theme(cx).clone();

        let card = match dialog {
            Dialog::Confirm(what) => {
                let what = *what;
                let (heading, body, confirm, destructive) = match what {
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
                            .w(px(340.))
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
