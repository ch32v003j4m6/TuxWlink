//! TuxWLink — a GNOME-style GUI for wlink (WCH-Link flasher), built with GPUI.
//! Wayland only.

mod app;
mod assets;
mod events;
mod i18n;
mod input;
mod state;
mod theme;
mod udev;
mod widgets;
mod wlink_log;
mod worker;

use gpui::{
    App, Application, Bounds, WindowBackgroundAppearance, WindowBounds, WindowDecorations,
    WindowOptions, prelude::*, px, size,
};

/// Fixed window height (including the client-side shadow inset).
const WINDOW_HEIGHT: gpui::Pixels = px(700.);

fn main() {
    let events = events::init();
    // The language of the last run, or the system's at the first start.
    i18n::set_lang(
        state::language()
            .as_deref()
            .and_then(i18n::Lang::from_code)
            .unwrap_or_else(i18n::Lang::from_env),
    );

    // This build ships only gpui's Wayland backend.
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        eprintln!("TuxWLink needs a Wayland session (WAYLAND_DISPLAY is not set).");
        std::process::exit(1);
    }

    Application::new()
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            input::bind_keys(cx);
            app::bind_keys(cx);

            let installed = cx.text_system().all_font_names();
            let font = theme::pick_font(&installed, theme::UI_FONTS, "Noto Sans");
            let mono = theme::pick_font(&installed, theme::MONO_FONTS, "DejaVu Sans Mono");
            cx.set_global(theme::Theme::light(font, mono));

            // The height is fixed: only the width can be changed.
            let bounds = Bounds::centered(None, size(px(600.), WINDOW_HEIGHT), cx);
            let mut events = Some(events);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: None,
                    window_background: WindowBackgroundAppearance::Transparent,
                    window_decorations: Some(WindowDecorations::Client),
                    window_min_size: Some(size(px(420.), WINDOW_HEIGHT)),
                    // Width 0 = no limit (xdg_toplevel.set_max_size).
                    window_max_size: Some(size(px(0.), WINDOW_HEIGHT)),
                    app_id: Some("io.github.tuxwlink".into()),
                    ..Default::default()
                },
                |window, cx| {
                    let t = cx.global::<theme::Theme>();
                    let themed = theme::Theme::for_appearance(
                        app::appearance(window),
                        t.font.clone(),
                        t.mono_font.clone(),
                    );
                    cx.set_global(themed);
                    window.set_window_title("TuxWLink");
                    cx.new(|cx| app::TuxWlink::new(events.take().expect("one window"), window, cx))
                },
            )
            .expect("failed to open the main window");

            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            cx.activate(true);
        });
}
