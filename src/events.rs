//! Events flowing from worker threads (and the `log` facade) to the UI.

use std::sync::{Mutex, OnceLock};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};

use crate::worker::{ProbeEntry, TargetInfo};

#[derive(Clone, Debug)]
pub struct LogLine {
    pub time: String,
    pub level: log::Level,
    pub message: String,
}

#[derive(Debug)]
pub enum AppEvent {
    Log(LogLine),
    Probes(Vec<ProbeEntry>),
    Target(TargetInfo),
    /// The detected chip's read protection changed (protect, unprotect,
    /// erase, flash with or without protection).
    Protection(bool),
    /// A step of the running job. `fraction` is the share of the job done.
    Progress {
        label: String,
        fraction: f32,
    },
    Finished {
        ok: bool,
        message: String,
    },
    /// State of automatic flashing.
    Auto(AutoEvent),
    /// Installing or removing the udev rule failed for another reason than
    /// a cancelled password dialog: offer the terminal commands.
    RootFailed {
        remove: bool,
        error: String,
    },
}

/// What automatic flashing is doing.
#[derive(Debug)]
pub enum AutoEvent {
    /// No chip connected (or the last one was removed).
    Waiting,
    /// A chip answered long enough and is being flashed.
    Flashing,
    /// The first chip of the run was flashed: from now on only chips of
    /// this model (or family, when the model is unknown) are flashed.
    Batch(String),
    /// The chip is done; the run waits for it to be removed.
    Done {
        outcome: AutoOutcome,
        message: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoOutcome {
    Ok,
    Failed,
    /// Already protected and left alone.
    Skipped,
}

static SENDER: OnceLock<Mutex<UnboundedSender<AppEvent>>> = OnceLock::new();

/// Creates the global event channel. Call once, before any worker runs.
pub fn init() -> UnboundedReceiver<AppEvent> {
    let (tx, rx) = unbounded();
    SENDER
        .set(Mutex::new(tx))
        .expect("events::init called twice");
    log::set_logger(&LOGGER).expect("logger already set");
    log::set_max_level(log::LevelFilter::Debug);
    rx
}

pub fn emit(event: AppEvent) {
    if let Some(tx) = SENDER.get()
        && let Ok(tx) = tx.lock()
    {
        let _ = tx.unbounded_send(event);
    }
}

struct UiLogger;
static LOGGER: UiLogger = UiLogger;

impl log::Log for UiLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        let target = metadata.target();
        if target.starts_with("wlink") || target.starts_with("tuxwlink") {
            // Debug lines are always kept; the log's Verbose switch only
            // decides whether they are shown, so it also reveals past ones.
            metadata.level() <= log::Level::Debug
        } else {
            // gpui, blade, naga … are noisy: only surface real problems.
            metadata.level() <= log::Level::Warn
        }
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let mut message = record.args().to_string();
        eprintln!("[{:<5} {}] {}", record.level(), record.target(), message);
        // wlink writes English; show its lines in the interface language.
        if record.target().starts_with("wlink")
            && let Some(translated) = crate::wlink_log::translate(&message)
        {
            message = translated;
        }
        // Only wlink / app messages belong in the user-facing console.
        let target = record.target();
        if target.starts_with("wlink") || target.starts_with("tuxwlink") {
            emit(AppEvent::Log(LogLine {
                time: chrono::Local::now().format("%H:%M:%S").to_string(),
                level: record.level(),
                message,
            }));
        }
    }

    fn flush(&self) {}
}
