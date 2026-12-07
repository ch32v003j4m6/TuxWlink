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
    /// A step of the running job. `fraction` is the share of the job done.
    Progress {
        label: String,
        fraction: f32,
    },
    Finished {
        ok: bool,
        message: String,
    },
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
        // wlink retries the attach a few times; its raw line is cryptic.
        if message.starts_with("error Protocol(85,") && message.ends_with("retrying...") {
            message = "No answer from the chip, retrying…".into();
        }
        eprintln!("[{:<5} {}] {}", record.level(), record.target(), message);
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
