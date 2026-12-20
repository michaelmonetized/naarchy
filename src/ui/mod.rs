pub mod calendar;
pub mod clipview;
pub mod costume;
pub mod drawer;
pub mod home;
pub mod hud;
pub mod liquid;
pub mod media;
pub mod motion;
pub mod notices;
pub mod panel;
pub mod pill;
pub mod plugins_view;
pub mod preferences;
pub mod shelfview;
pub mod timer;
pub mod welcome;

#[cfg(test)]
mod seasonal_tests;

/// Nerd Font glyphs used as UI chrome (not content). One family, one size
/// scale — never mix emoji into the chrome.
#[allow(dead_code)]
pub mod g {
    pub const HOME: &str = "\u{f015}";
    pub const INBOX: &str = "\u{f01c}";
    pub const CLIP: &str = "\u{f0ea}";
    pub const GRID: &str = "\u{f00a}";
    pub const CAL: &str = "\u{f133}";
    pub const PLAY: &str = "\u{f04b}";
    pub const PAUSE: &str = "\u{f04c}";
    pub const PREV: &str = "\u{f048}";
    pub const NEXT: &str = "\u{f051}";
    pub const SHUFFLE: &str = "\u{f074}";
    pub const REPEAT: &str = "\u{f01e}";
    pub const CHEV_L: &str = "\u{f053}";
    pub const CHEV_R: &str = "\u{f054}";
    pub const CLOCK: &str = "\u{f017}";
    pub const MUSIC: &str = "\u{f001}";
    pub const CHECK: &str = "\u{f00c}";
    pub const FOLDER: &str = "\u{f07b}";
    pub const IMAGE: &str = "\u{f03e}";
    pub const FILE: &str = "\u{f15b}";
    pub const TEXT: &str = "\u{f0f6}";
    pub const SETTINGS: &str = "\u{f013}";
    pub const PLUS: &str = "\u{f067}";
    pub const PUZZLE: &str = "\u{f12e}";
}

use crate::clip_store::ClipStore;
use crate::config::Config;
use crate::services::MediaState;
use crate::shelf_store::ShelfStore;
use crate::widget_store::WidgetStore;
use gtk4::gdk;
use gtk4::prelude::*;
use gtk4::Orientation;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Home,
    Inbox,
    Clipboard,
    Widgets,
    Calendar,
    Plugins,
}

impl Tab {
    pub fn label(self) -> &'static str {
        match self {
            Tab::Home => "Home",
            Tab::Inbox => "Inbox",
            Tab::Clipboard => "Clipboard",
            Tab::Widgets => "Widgets",
            Tab::Calendar => "Calendar",
            Tab::Plugins => "Plugins",
        }
    }
    pub fn all() -> [Tab; 6] {
        [
            Tab::Home,
            Tab::Inbox,
            Tab::Clipboard,
            Tab::Widgets,
            Tab::Calendar,
            Tab::Plugins,
        ]
    }

    /// Parse a CLI tab name.
    ///
    /// Accepts the dock names and the cheap aliases (`shelf` → Inbox, `clip` →
    /// Clipboard, `activities` → Plugins, etc.). Unknown names return `None`.
    ///
    /// Arguments:
    /// - `s`: token after `naarchy tab`
    ///
    /// Returns: the tab, or `None` if the name is not recognized.
    pub fn from_cli(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "home" | "start" => Some(Tab::Home),
            "inbox" | "files" | "shelf" | "drops" => Some(Tab::Inbox),
            "clipboard" | "clip" => Some(Tab::Clipboard),
            "widgets" | "drawer" | "grid" => Some(Tab::Widgets),
            "calendar" | "cal" => Some(Tab::Calendar),
            "plugins" | "plugin" | "activities" | "activity" => Some(Tab::Plugins),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct TimerState {
    pub end_at: u64,
    pub paused_remaining: Option<u64>,
    pub total: u64,
}

impl TimerState {
    pub fn remaining_secs(&self) -> u64 {
        match self.paused_remaining {
            Some(r) => r,
            None => {
                let now = now_secs();
                self.end_at.saturating_sub(now)
            }
        }
    }
    pub fn running(&self) -> bool {
        self.paused_remaining.is_none() && self.remaining_secs() > 0
    }

    /// True the first tick after the countdown hits zero.
    pub fn just_finished(&self, done_until: u64) -> bool {
        self.paused_remaining.is_none() && self.remaining_secs() == 0 && done_until == 0
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// State shared across every UI surface. Main-thread only (Rc).
pub struct Shared {
    pub cfg: RefCell<Config>,
    pub dark: Cell<bool>,
    pub expanded: Cell<bool>,
    pub pinned: Cell<bool>,
    pub fullscreen_hide: Cell<bool>,
    pub shelf: RefCell<ShelfStore>,
    pub clips: RefCell<ClipStore>,
    pub media: RefCell<Option<MediaState>>,
    pub tab: Cell<Tab>,
    pub timer: RefCell<Option<TimerState>>,
    /// Widgets placed on the Home shelf (persisted).
    pub widgets: RefCell<WidgetStore>,
    /// Meetings for today (refreshed from ICS feeds), sorted by start.
    pub cal_events: RefCell<Vec<crate::services::calendar::CalEvent>>,
    /// Live activities and Home widgets published by plugin packages.
    pub plugins: RefCell<crate::plugins::Board>,
    /// Cached plain-text sandbox badge per plugin name (refreshed once per inventory update).
    pub plugin_sandboxes: RefCell<std::collections::HashMap<String, String>>,
    /// Notifications waiting on the bell, plus do-not-disturb state.
    pub notices: RefCell<notices::Inbox>,
    /// Show a transient "Done" state in the pill after a timer finishes.
    pub timer_done_until: Cell<u64>,
    pub media_cmd:
        RefCell<Option<tokio::sync::mpsc::UnboundedSender<crate::services::mpris::MediaCmd>>>,
    pub notif_cmd:
        RefCell<Option<tokio::sync::mpsc::UnboundedSender<crate::services::notifd::NotifCmd>>>,
    /// UI-originated events (timer done, etc.) fed back into the event pump
    pub ui_tx: RefCell<Option<crate::services::EventTx>>,
    /// App-level "expand all panels" closure, set once by app::run
    pub expand_all_cb: RefCell<Option<Box<dyn Fn()>>>,
    /// Cached palette to avoid per-frame omarchy file I/O (see theme::resolve)
    cached_palette: RefCell<crate::theme::Palette>,
}

impl Shared {
    pub fn new(cfg: Config) -> Rc<Self> {
        let dark = true;
        // Skip Omarchy disk reads here; app::run() calls restyle() immediately.
        let palette = crate::theme::resolve_with(&cfg, dark, None, None);
        Rc::new(Self {
            cfg: RefCell::new(cfg),
            dark: Cell::new(dark),
            expanded: Cell::new(false),
            pinned: Cell::new(false),
            fullscreen_hide: Cell::new(false),
            shelf: RefCell::new(ShelfStore::load()),
            clips: RefCell::new(ClipStore::load()),
            media: RefCell::new(None),
            tab: Cell::new(Tab::Home),
            timer: RefCell::new(None),
            widgets: RefCell::new(WidgetStore::load()),
            cal_events: RefCell::new(Vec::new()),
            plugins: RefCell::new(crate::plugins::Board::default()),
            plugin_sandboxes: RefCell::new(std::collections::HashMap::new()),
            notices: RefCell::new(notices::Inbox::default()),
            timer_done_until: Cell::new(0),
            media_cmd: RefCell::new(None),
            notif_cmd: RefCell::new(None),
            ui_tx: RefCell::new(None),
            expand_all_cb: RefCell::new(None),
            cached_palette: RefCell::new(palette),
        })
    }

    pub fn restyle(&self) {
        // Drop every RefCell guard before GTK applies CSS. Adding a provider
        // redraws immediately; a live `cfg` borrow there is a SIGABRT.
        let css = {
            let cfg = self.cfg.borrow();
            let pal = crate::theme::resolve(&cfg, self.dark.get());
            let mut css = crate::theme::build_css_for(&cfg, &pal);
            *self.cached_palette.borrow_mut() = pal;
            let reduced = cfg.appearance.reduce_motion
                || gtk4::Settings::default().is_some_and(|s| !s.is_gtk_enable_animations());
            if reduced {
                css.push_str("\n* { transition-duration: 0ms; animation: none; }\n");
            }
            css
        };
        thread_local! {
            static CSS: RefCell<Option<gtk4::CssProvider>> = const { RefCell::new(None) };
        }
        CSS.with(|slot| {
            let mut slot = slot.borrow_mut();
            let provider = slot.get_or_insert_with(|| {
                let p = gtk4::CssProvider::new();
                if let Some(display) = gdk::Display::default() {
                    gtk4::style_context_add_provider_for_display(
                        &display,
                        &p,
                        gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
                    );
                }
                p
            });
            provider.load_from_string(&css);
        });
    }

    pub fn palette(&self) -> crate::theme::Palette {
        self.cached_palette.borrow().clone()
    }

    pub fn accent_rgb(&self) -> (u8, u8, u8) {
        self.cached_palette.borrow().accent_rgb
    }
}

thread_local! {
    /// Process-wide handle to Shared, set once by app::run on the GTK thread.
    pub static SHARED: RefCell<Option<Rc<Shared>>> = const { RefCell::new(None) };
}

pub fn with_shared<R>(f: impl FnOnce(&Rc<Shared>) -> R) -> Option<R> {
    SHARED.with(|s| s.borrow().as_ref().map(f))
}

// ---------- tiny widget helpers ----------

pub(crate) fn vbox(spacing: i32) -> gtk4::Box {
    gtk4::Box::new(Orientation::Vertical, spacing)
}
pub(crate) fn hbox(spacing: i32) -> gtk4::Box {
    gtk4::Box::new(Orientation::Horizontal, spacing)
}

pub(crate) fn decorative_label(classes: &[&str], text: &str) -> gtk4::Label {
    let l = gtk4::Label::builder()
        .label(text)
        .use_markup(false)
        .accessible_role(gtk4::AccessibleRole::Presentation)
        .build();
    if !classes.is_empty() {
        l.set_css_classes(classes);
    }
    l
}

/// Plain-text GTK4 label with `use_markup = false` enforced explicitly.
/// Required for all untrusted plugin-supplied strings (Section 4.2).
pub(crate) fn plain_label(classes: &[&str], text: &str) -> gtk4::Label {
    let l = label(classes, text);
    l.set_use_markup(false);
    l
}

pub(crate) fn label(classes: &[&str], text: &str) -> gtk4::Label {
    let l = gtk4::Label::new(Some(text));
    if !classes.is_empty() {
        l.set_css_classes(classes);
    }
    l
}

pub(crate) fn glyph_btn(classes: &[&str], glyph: &str) -> gtk4::Button {
    let b = gtk4::Button::new();
    b.set_has_frame(false);
    b.set_css_classes(classes);
    b.set_child(Some(&label(&["na-glyph"], glyph)));
    b.set_cursor_from_name(Some("pointer"));
    b
}

/// Give icon controls a spoken name as well as a pointer hint.
pub(crate) fn describe(widget: &impl IsA<gtk4::Widget>, text: &str) {
    if widget.tooltip_text().as_deref() == Some(text) {
        return;
    }
    widget.set_tooltip_text(Some(text));
    widget
        .as_ref()
        .update_property(&[gtk4::accessible::Property::Label(text)]);
}

pub(crate) fn page_heading(title: &str, subtitle: &str) -> gtk4::Box {
    let head = vbox(4);
    head.add_css_class("na-page-head");
    let title = label(&["na-page-title"], title);
    title.set_xalign(0.0);
    let subtitle = label(&["na-page-subtitle"], subtitle);
    subtitle.set_xalign(0.0);
    subtitle.set_wrap(true);
    head.append(&title);
    head.append(&subtitle);
    head
}

pub(crate) fn empty_state(icon: &str, title: &str, detail: &str) -> gtk4::Box {
    let state = vbox(8);
    state.add_css_class("na-empty-state");
    state.set_vexpand(true);
    state.set_valign(gtk4::Align::Center);
    let glyph = label(&["na-empty-icon"], icon);
    let title = label(&["na-empty-title"], title);
    let detail = label(&["na-empty-detail"], detail);
    detail.set_wrap(true);
    detail.set_justify(gtk4::Justification::Center);
    detail.set_max_width_chars(44);
    state.append(&glyph);
    state.append(&title);
    state.append(&detail);
    state
}

/// Popovers must be unparented after closing or every context click retains a
/// widget tree and its callbacks until the row is destroyed.
pub(crate) fn context_menu() -> (gtk4::Popover, gtk4::Box) {
    let pop = gtk4::Popover::new();
    pop.add_css_class("na-pop");
    let menu = vbox(4);
    pop.set_child(Some(&menu));
    pop.connect_closed(|pop| {
        pop.set_child(None::<&gtk4::Widget>);
        pop.unparent();
    });
    (pop, menu)
}

pub(crate) fn menu_button(text: &str) -> gtk4::Button {
    let button = gtk4::Button::with_label(text);
    button.set_has_frame(false);
    button.set_halign(gtk4::Align::Fill);
    button
}

/// Avoid needless layout invalidations from the one-second UI clock.
pub(crate) fn set_label_text(label: &gtk4::Label, text: &str) {
    if label.text().as_str() != text {
        label.set_text(text);
    }
}

/// Map a gtk4::ApplicationWindow onto the layer-shell protocol, top-center overlay.
pub(crate) fn setup_layer(win: &gtk4::ApplicationWindow, monitor: Option<&gdk::Monitor>) {
    setup_layer_with(win, monitor, gtk4_layer_shell::Layer::Overlay);
}

/// Variant that pins a window to a specific layer. The pill floats on
/// `Overlay` so it always sits above the panel (`Top`) and other bars.
pub(crate) fn setup_layer_with(
    win: &gtk4::ApplicationWindow,
    monitor: Option<&gdk::Monitor>,
    layer: gtk4_layer_shell::Layer,
) {
    use gtk4_layer_shell::{Edge, KeyboardMode, LayerShell};
    win.init_layer_shell();
    win.set_layer(layer);
    win.set_exclusive_zone(-1);
    win.set_monitor(monitor);
    win.set_anchor(Edge::Top, true);
    win.set_keyboard_mode(KeyboardMode::OnDemand);
    win.set_namespace(Some("naarchy"));
    win.add_css_class("naarchy");
}

pub(crate) type Callback = Rc<RefCell<Option<Box<dyn Fn()>>>>;

/// Format a duration as `mm:ss`, or `h:mm:ss` once it crosses an hour.
pub(crate) fn fmt_mmss(secs: u64) -> String {
    if secs >= 3600 {
        fmt_hms(secs)
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

/// Format a duration as `h:mm:ss` (matches the timer card).
pub(crate) fn fmt_hms(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{h}:{m:02}:{s:02}")
}

#[cfg(test)]
mod tests {
    use super::{fmt_hms, fmt_mmss, TimerState};

    #[test]
    fn hms_matches_the_card() {
        assert_eq!(fmt_hms(0), "0:00:00");
        assert_eq!(fmt_hms(290 * 60), "4:50:00");
        assert_eq!(fmt_hms(65), "0:01:05");
    }

    #[test]
    fn mmss_stays_compact_under_an_hour() {
        assert_eq!(fmt_mmss(59), "00:59");
        assert_eq!(fmt_mmss(1500), "25:00");
        assert_eq!(fmt_mmss(3600), "1:00:00");
    }

    #[test]
    fn running_is_false_at_zero_so_fire_must_not_use_it() {
        let t = TimerState {
            end_at: 0,
            paused_remaining: None,
            total: 30,
        };
        assert!(!t.running());
        assert!(t.just_finished(0));
        assert!(!t.just_finished(1));
    }

    #[test]
    fn plugins_tab_parses_cli_aliases() {
        for alias in ["plugins", "plugin", "activities", "activity", "Activities"] {
            assert_eq!(super::Tab::from_cli(alias), Some(super::Tab::Plugins));
        }
        assert_eq!(super::Tab::Plugins.label(), "Plugins");
        assert!(super::Tab::all().contains(&super::Tab::Plugins));
    }
}
