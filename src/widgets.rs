//! libadwaita-style building blocks: buttons, switches, boxed lists, rows,
//! preference groups, progress bar, spinner and status page.
//!
//! The current [`Theme`] is a gpui global, so these stateless components can
//! read it while rendering.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, ClickEvent, Div, ElementId, FontWeight, Global,
    Hsla, IntoElement, SharedString, Svg, Transformation, Window, div, percentage, prelude::*, px,
    svg,
};

use crate::theme::{Theme, alpha};

impl Global for Theme {}

pub fn theme(cx: &App) -> &Theme {
    cx.global::<Theme>()
}

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;
type ToggleHandler = Box<dyn Fn(bool, &mut Window, &mut App) + 'static>;

/// Embedded symbolic icon, tinted with `color`.
pub fn icon(name: &str, size: f32, color: Hsla) -> Svg {
    svg()
        .path(SharedString::from(format!("icons/{name}.svg")))
        .size(px(size))
        .flex_none()
        .text_color(color)
}

pub fn spinner(id: impl Into<ElementId>, size: f32, color: Hsla) -> impl IntoElement {
    icon("spinner", size, color).with_animation(
        id,
        Animation::new(Duration::from_millis(900)).repeat(),
        |svg, delta| svg.with_transformation(Transformation::rotate(percentage(delta))),
    )
}

// ---------------------------------------------------------------------------
// Button

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    /// Neutral filled button.
    Normal,
    /// Transparent until hovered (header bar, row suffixes).
    Flat,
    /// Accent-coloured call to action.
    Suggested,
    /// Red, for destructive actions.
    Destructive,
}

#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    label: Option<SharedString>,
    icon: Option<&'static str>,
    kind: ButtonKind,
    pill: bool,
    circular: bool,
    toggled: bool,
    disabled: bool,
    loading: bool,
    wide: bool,
    shrink: bool,
    tooltip: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl Button {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            label: None,
            icon: None,
            kind: ButtonKind::Normal,
            pill: false,
            circular: false,
            toggled: false,
            disabled: false,
            loading: false,
            wide: false,
            shrink: false,
            tooltip: None,
            on_click: None,
        }
    }
    /// Stretch to fill the parent (dialog responses).
    pub fn wide(mut self) -> Self {
        self.wide = true;
        self
    }
    /// May get narrower than its label: the label then ends in "…" and the
    /// icon stays (rows of buttons in long translations).
    pub fn shrink(mut self) -> Self {
        self.shrink = true;
        self
    }
    /// Text shown on hover: for buttons with only an icon.
    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }
    pub fn icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }
    pub fn kind(mut self, kind: ButtonKind) -> Self {
        self.kind = kind;
        self
    }
    pub fn flat(self) -> Self {
        self.kind(ButtonKind::Flat)
    }
    pub fn suggested(self) -> Self {
        self.kind(ButtonKind::Suggested)
    }
    pub fn destructive(self) -> Self {
        self.kind(ButtonKind::Destructive)
    }
    /// Large rounded call-to-action (`.pill`).
    pub fn pill(mut self) -> Self {
        self.pill = true;
        self
    }
    pub fn circular(mut self) -> Self {
        self.circular = true;
        self
    }
    /// Round icon button as tall as a pill, to sit next to one.
    pub fn pill_icon(mut self) -> Self {
        self.pill = true;
        self.circular = true;
        self
    }
    pub fn toggled(mut self, toggled: bool) -> Self {
        self.toggled = toggled;
        self
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    pub fn loading(mut self, loading: bool) -> Self {
        self.loading = loading;
        self
    }
    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }
}

impl RenderOnce for Button {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = theme(cx).clone();
        let (bg, hover, active, fg) = match self.kind {
            ButtonKind::Normal => (
                if self.toggled {
                    t.button_active
                } else {
                    t.button_bg
                },
                t.button_hover,
                t.button_active,
                t.fg,
            ),
            ButtonKind::Flat => (
                if self.toggled {
                    t.button_bg
                } else {
                    alpha(t.fg, 0.0)
                },
                t.flat_hover,
                t.button_active,
                t.fg,
            ),
            ButtonKind::Suggested => (t.accent_bg, t.accent_bg_hover, t.accent_bg, t.on_accent),
            ButtonKind::Destructive => (
                t.destructive_bg,
                t.destructive_bg.blend(alpha(gpui::white(), 0.1)),
                t.destructive_bg,
                gpui::white(),
            ),
        };
        let icon_only = self.label.is_none();
        let round_pill = self.pill && self.circular;
        let height = if self.pill {
            36.
        } else if self.circular {
            22.
        } else {
            28.
        };
        let icon_color = fg;

        let tooltip = self.tooltip;
        let mut el = div()
            .id(self.id)
            .when_some(tooltip, |d, text| {
                d.tooltip(move |_, cx| cx.new(|_| Tooltip(text.clone())).into())
            })
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .h(px(height))
            .bg(bg)
            .text_color(fg)
            .font_weight(FontWeight::BOLD)
            .when(self.wide, |d| d.flex_1())
            .when(self.shrink, |d| {
                d.flex_shrink().min_w(px(28.)).overflow_hidden()
            })
            .when(round_pill, |d| d.w(px(36.)).rounded(px(9999.)))
            .when(self.pill && !round_pill, |d| {
                d.px(px(24.)).rounded(px(9999.)).min_w(px(160.))
            })
            .when(self.circular && !round_pill, |d| {
                d.w(px(22.)).rounded(px(9999.))
            })
            .when(!self.pill && !self.circular, |d| {
                d.rounded(px(6.))
                    .when(icon_only, |d| d.w(px(28.)))
                    .when(!icon_only, |d| d.px(px(10.)))
            });

        if self.loading {
            // Busy buttons keep full colour but ignore clicks.
        } else if self.disabled {
            el = el.opacity(0.5);
        } else {
            el = el
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .active(move |s| s.bg(active));
            if let Some(handler) = self.on_click {
                el = el.on_click(move |e, w, cx| handler(e, w, cx));
            }
        }

        let el = if self.loading {
            el.child(spinner("btn-spinner", 14., icon_color))
        } else {
            el.when_some(self.icon, |d, name| {
                d.child(icon(
                    name,
                    if round_pill {
                        16.
                    } else if self.circular {
                        12.
                    } else {
                        14.
                    },
                    icon_color,
                ))
            })
        };
        let shrink = self.shrink;
        el.when_some(self.label, |d, label| {
            d.when(shrink, |d| {
                d.child(div().min_w_0().truncate().child(label.clone()))
            })
            .when(!shrink, |d| d.child(label))
        })
    }
}

// ---------------------------------------------------------------------------
// Switch

#[derive(IntoElement)]
pub struct Switch {
    id: ElementId,
    on: bool,
    disabled: bool,
    on_toggle: Option<ToggleHandler>,
}

impl Switch {
    pub fn new(id: impl Into<ElementId>, on: bool) -> Self {
        Self {
            id: id.into(),
            on,
            disabled: false,
            on_toggle: None,
        }
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    pub fn on_toggle(mut self, f: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_toggle = Some(Box::new(f));
        self
    }
}

impl RenderOnce for Switch {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = theme(cx);
        let track = if self.on { t.accent_bg } else { t.switch_off };
        let knob_shadow = t.shadow;
        let on = self.on;
        let mut el = div()
            .id(self.id)
            .flex_none()
            .w(px(38.))
            .h(px(22.))
            .p(px(3.))
            .rounded(px(9999.))
            .bg(track)
            .flex()
            .items_center()
            .when(on, |d| d.justify_end())
            .child(
                div()
                    .size(px(16.))
                    .rounded(px(9999.))
                    .bg(gpui::white())
                    .shadow(vec![gpui::BoxShadow {
                        color: knob_shadow,
                        offset: gpui::point(px(0.), px(1.)),
                        blur_radius: px(2.),
                        spread_radius: px(0.),
                    }]),
            );
        if self.disabled {
            el = el.opacity(0.5);
        } else {
            el = el.cursor_pointer();
            if let Some(f) = self.on_toggle {
                el = el.on_click(move |_, w, cx| {
                    cx.stop_propagation();
                    f(!on, w, cx)
                });
            }
        }
        el
    }
}

// ---------------------------------------------------------------------------
// Rows and lists

/// `AdwActionRow`: title, optional subtitle, prefix icon and suffix widgets.
#[derive(IntoElement)]
pub struct Row {
    id: ElementId,
    title: SharedString,
    subtitle: Option<SharedString>,
    icon: Option<&'static str>,
    suffix: Vec<AnyElement>,
}

impl Row {
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            subtitle: None,
            icon: None,
            suffix: vec![],
        }
    }
    pub fn subtitle(mut self, s: impl Into<SharedString>) -> Self {
        self.subtitle = Some(s.into());
        self
    }
    pub fn icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }
    pub fn suffix(mut self, el: impl IntoElement) -> Self {
        self.suffix.push(el.into_any_element());
        self
    }
}

impl RenderOnce for Row {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = theme(cx).clone();
        div()
            .id(self.id)
            .flex()
            .items_center()
            .gap(px(10.))
            .min_h(px(40.))
            .px(px(12.))
            .py(px(4.))
            .when_some(self.icon, |d, name| d.child(icon(name, 14., t.fg_dim)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_color(t.fg).truncate().child(self.title))
                    .when_some(self.subtitle, |d, s| {
                        d.child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(15.))
                                .text_color(t.fg_dim)
                                .truncate()
                                .child(s),
                        )
                    }),
            )
            .children(self.suffix)
    }
}

/// `.boxed-list`: a rounded card whose rows are separated by hairlines.
pub fn boxed_list(cx: &App, rows: Vec<AnyElement>) -> Div {
    let t = theme(cx);
    let border = t.border;
    let n = rows.len();
    div()
        .flex()
        .flex_col()
        .bg(t.card_bg)
        .rounded(px(10.))
        .border_1()
        .border_color(border)
        .overflow_hidden()
        .shadow(vec![gpui::BoxShadow {
            color: alpha(t.shadow, t.shadow.a * 0.35),
            offset: gpui::point(px(0.), px(1.)),
            blur_radius: px(3.),
            spread_radius: px(0.),
        }])
        .children(rows.into_iter().enumerate().map(move |(i, row)| {
            div()
                .when(i + 1 < n, |d| d.border_b_1().border_color(border))
                .child(row)
        }))
}

/// Pill-shaped tag, e.g. "RV mode".
pub fn tag(text: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .flex_none()
        .px(px(8.))
        .py(px(1.))
        .rounded(px(9999.))
        .text_size(px(11.))
        .font_weight(FontWeight::BOLD)
        .text_color(color)
        .bg(alpha(color, 0.15))
        .child(text.into())
}

/// Determinate bar with an optional moving highlight while work is ongoing.
pub fn progress_bar(cx: &App, fraction: f32, active: bool) -> impl IntoElement {
    let t = theme(cx);
    let accent = t.accent_bg;
    let fraction = fraction.clamp(0.0, 1.0);
    div()
        .relative()
        .w_full()
        .h(px(4.))
        .rounded(px(9999.))
        .bg(t.switch_off)
        .overflow_hidden()
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .h_full()
                .w(gpui::relative(fraction))
                .rounded(px(9999.))
                .bg(accent),
        )
        .when(active, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .h_full()
                    .w(gpui::relative(0.25))
                    .rounded(px(9999.))
                    .bg(alpha(accent, 0.45))
                    .with_animation(
                        "progress-pulse",
                        Animation::new(Duration::from_millis(1400)).repeat(),
                        |el, delta| el.left(gpui::relative(delta * 1.25 - 0.25)),
                    ),
            )
        })
}

/// Shadow used for popovers and dialogs.
/// Hover text of a button (`Button::tooltip`).
pub struct Tooltip(SharedString);

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        div()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(6.))
            .bg(t.popover_bg)
            .border_1()
            .border_color(t.border)
            .shadow(popover_shadow(t))
            .text_size(px(12.5))
            .text_color(t.fg)
            .child(self.0.clone())
    }
}

pub fn popover_shadow(t: &Theme) -> Vec<gpui::BoxShadow> {
    vec![
        gpui::BoxShadow {
            color: t.shadow,
            offset: gpui::point(px(0.), px(4.)),
            blur_radius: px(16.),
            spread_radius: px(0.),
        },
        gpui::BoxShadow {
            color: alpha(t.shadow, t.shadow.a * 0.6),
            offset: gpui::point(px(0.), px(0.)),
            blur_radius: px(1.),
            spread_radius: px(1.),
        },
    ]
}

pub fn any(el: impl IntoElement) -> AnyElement {
    el.into_any_element()
}
