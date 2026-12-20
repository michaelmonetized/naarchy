use super::motion::{self, Spring};
use super::{fmt_mmss, hbox, label, Callback, Shared};
use gtk4::prelude::*;
use gtk4::{gdk, ApplicationWindow, EventControllerMotion, GestureClick, Label};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const PILL_H: i32 = super::liquid::NOTCH_H as i32;
const LIVE_H: i32 = super::liquid::LIVE_H as i32;
const PILL_ART_PX: i32 = 32;

/// Which content pair is currently wrapped around the notch.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mood {
    None,
    Done,
    Timer,
    Media,
    Files,
    /// A plugin live activity (see `crate::plugins`).
    Plugin,
    /// Notifications waiting: bell + count (see `super::notices`).
    Notices,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ActivePluginAction {
    plugin: String,
    id: String,
    action: crate::plugins::protocol::Action,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
enum ClickDecision {
    TogglePanel,
    Dispatch(ActivePluginAction),
    OpenActivities,
}

#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
fn decide_pill_click(
    mood: Mood,
    expanded: bool,
    plugins_enabled: bool,
    primary_button: bool,
    hit_action_btn: bool,
    hit_more_btn: bool,
    more: usize,
    active_action: Option<&ActivePluginAction>,
) -> ClickDecision {
    if !expanded && plugins_enabled && primary_button && mood == Mood::Plugin {
        if hit_more_btn && more > 0 {
            return ClickDecision::OpenActivities;
        }
        if hit_action_btn {
            if let Some(action) = active_action {
                return ClickDecision::Dispatch(action.clone());
            }
        }
    }
    ClickDecision::TogglePanel
}

/// Guard `hover_open` when interactive plugin buttons (action or `+N`) sit on
/// the right ear so approaching or hovering them never prematurely hides the pill.
fn should_hover_expand_pill(
    expanded: bool,
    fullscreen_hide: bool,
    hover_enabled: bool,
    right_interactive_visible: bool,
    over_right_interactive: bool,
    over_notch: bool,
) -> bool {
    if expanded || fullscreen_hide || !hover_enabled || over_right_interactive {
        return false;
    }
    if right_interactive_visible {
        over_notch
    } else {
        true
    }
}

fn plugin_base_accessible_label(stable_label: &str, more: usize) -> String {
    match more {
        0 => stable_label.to_string(),
        1 => format!("{stable_label}, and 1 more activity"),
        n => format!("{stable_label}, and {n} more activities"),
    }
}

fn plugin_action_accessible_label(
    stable_label: &str,
    more: usize,
    action: &crate::plugins::protocol::Action,
) -> String {
    let base = plugin_base_accessible_label(stable_label, more);
    match action {
        crate::plugins::protocol::Action::Url(url) => {
            match crate::plugins::protocol::url_display_host(url) {
                Some(host) => format!("{base}. Activate to open link ({host})."),
                None => format!("{base}. Activate to open link."),
            }
        }
        crate::plugins::protocol::Action::Invoke { .. } => {
            format!("{base}. Activate to run plugin action.")
        }
    }
}

fn plugin_more_accessible_label(more: usize) -> String {
    let total = more.saturating_add(1);
    format!("Show all {total} active plugin activities")
}

fn picked_hits_widget(
    win: &ApplicationWindow,
    x: f64,
    y: f64,
    target: &impl IsA<gtk4::Widget>,
) -> bool {
    let target = target.upcast_ref::<gtk4::Widget>();
    if !target.is_visible() {
        return false;
    }
    win.pick(x, y, gtk4::PickFlags::DEFAULT)
        .is_some_and(|picked| picked == *target || picked.is_ancestor(target))
}

pub struct PillUi {
    pub win: ApplicationWindow,
    canvas: gtk4::DrawingArea,
    root: gtk4::Box,
    left_box: gtk4::Box,
    mid_box: gtk4::Box,
    right_box: gtk4::Box,
    clock_label: Label,
    timer_icon: Label,
    timer_count: Label,
    media_art: gtk4::Box,
    media_icon: Label,
    media_title: Label,
    files_icon: Label,
    files_count: Label,
    files_pile: gtk4::Box,
    plugin_icon: Label,
    plugin_text: Label,
    plugin_action_btn: gtk4::Button,
    plugin_action_label: Label,
    plugin_more_btn: gtk4::Button,
    plugin_more_label: Label,
    active_plugin_action: Rc<RefCell<Option<ActivePluginAction>>>,
    notice_icon: Label,
    notice_count: Label,
    /// Small bell + count riding along while another activity owns the ears.
    notice_badge: gtk4::Box,
    notice_badge_icon: Label,
    notice_badge_count: Label,
    last_pile: RefCell<String>,
    flash: Rc<Cell<f64>>,
    flash_vel: Rc<Cell<f64>>,
    flash_tick: Rc<Cell<Option<gtk4::TickCallbackId>>>,
    w_cur: Rc<Cell<f64>>,
    w_vel: Rc<Cell<f64>>,
    w_target: Rc<Cell<f64>>,
    h_cur: Rc<Cell<f64>>,
    h_vel: Rc<Cell<f64>>,
    h_target: Rc<Cell<f64>>,
    w_tick: Rc<Cell<Option<gtk4::TickCallbackId>>>,
    last_art_path: RefCell<Option<String>>,
    last_mood: Cell<Mood>,
    base_w: i32,
    show_clock: bool,
    costume: Rc<RefCell<Option<super::costume::Decoration>>>,
}

impl PillUi {
    pub fn set_costume(&self, costume: Option<crate::seasonal::Costume>) {
        super::costume::update(&self.costume, &self.win, costume);
    }
    pub fn build(
        app: &gtk4::Application,
        shared: &Rc<Shared>,
        monitor: Option<&gdk::Monitor>,
        on_click: Callback,
    ) -> Self {
        let (base_w, margin_top, show_clock) = {
            let cfg = shared.cfg.borrow();
            let w = if cfg.appearance.notch_mode {
                cfg.appearance.pill_width_notch
            } else {
                cfg.appearance.pill_width_island
            };
            (w.max(64), cfg.appearance.margin_top, cfg.clock.show_in_pill)
        };

        // Resolve the capsule colors/geometry once (config + omarchy theme).
        // use cached palette to avoid per-build file I/O
        let pal = shared.palette();
        let fill = (0u8, 0u8, 0u8);
        let flash_color = pal.accent_rgb;

        let win = ApplicationWindow::builder()
            .application(app)
            .title("naarchy-pill")
            .decorated(false)
            .resizable(true)
            .default_width(base_w)
            .default_height(PILL_H)
            .build();

        super::setup_layer(&win, monitor);
        use gtk4_layer_shell::{Edge, LayerShell};
        win.set_margin(Edge::Top, margin_top);
        win.set_width_request(base_w);
        win.set_height_request(PILL_H);

        // Left bubble — grows to the left of the notch while something is active.
        // Inset from the window edge so the glyph never rides the capsule's
        // top-left ear carve (or spills off the window during the width spring).
        let left_box = hbox(4);
        left_box.set_css_classes(&["na-bubble"]);
        left_box.set_margin_start(12);
        left_box.set_visible(false);

        let timer_icon = label(&["na-bubble-text", "na-glyph"], super::g::CLOCK);
        let media_art = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        media_art.set_css_classes(&["na-media-art--chip"]);
        media_art.set_valign(gtk4::Align::Center);
        media_art.set_halign(gtk4::Align::Center);
        media_art.set_overflow(gtk4::Overflow::Hidden);
        media_art.set_hexpand(false);
        media_art.set_vexpand(false);
        media_art.set_size_request(PILL_ART_PX, PILL_ART_PX);
        media_art.set_visible(false);
        let media_icon = label(&["na-bubble-text", "na-glyph"], super::g::MUSIC);
        media_icon.set_visible(false);
        let files_icon = label(&["na-bubble-text", "na-glyph"], super::g::FOLDER);
        let files_pile = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        files_pile.set_valign(gtk4::Align::Center);
        files_pile.set_visible(false);
        left_box.append(&timer_icon);
        left_box.append(&media_art);
        left_box.append(&media_icon);
        left_box.append(&files_icon);
        left_box.append(&files_pile);
        let plugin_icon = super::decorative_label(&["na-bubble-text", "na-glyph"], "");
        plugin_icon.set_visible(false);
        left_box.append(&plugin_icon);
        let notice_icon =
            super::decorative_label(&["na-bubble-text", "na-glyph"], super::notices::BELL);
        notice_icon.set_visible(false);
        left_box.append(&notice_icon);

        // Center of the island. Idle: this IS the pill. Live: it hexpands so
        // leading/trailing activities sit on the ears, not on top of each other.
        let notch_box = hbox(8);
        notch_box.set_css_classes(&["na-pill"]);
        notch_box.set_size_request(base_w, PILL_H);
        notch_box.set_halign(gtk4::Align::Fill);
        notch_box.set_valign(gtk4::Align::Center);
        notch_box.set_hexpand(true);

        let clock_label = label(&["na-chip"], "");
        clock_label.set_visible(show_clock);
        let mid_spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        mid_spacer.set_hexpand(true);
        notch_box.append(&clock_label);
        notch_box.append(&mid_spacer);

        // Right bubble — grows to the right of the notch
        let right_box = hbox(4);
        right_box.set_css_classes(&["na-bubble"]);
        right_box.set_margin_end(12);
        right_box.set_visible(false);

        let timer_count = label(&["na-bubble-text", "na-pill-count"], "00:00");
        timer_count.set_width_chars(5);
        timer_count.set_xalign(1.0);
        let media_title = label(&["na-bubble-text"], "");
        media_title.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        media_title.set_single_line_mode(true);
        media_title.set_width_chars(22);
        media_title.set_max_width_chars(28);
        media_title.set_xalign(1.0);
        let files_count = label(&["na-bubble-text"], "0");
        right_box.append(&timer_count);
        right_box.append(&media_title);
        right_box.append(&files_count);
        let plugin_text = super::plain_label(&["na-bubble-text"], "");
        plugin_text.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        plugin_text.set_single_line_mode(true);
        plugin_text.set_width_chars(22);
        plugin_text.set_max_width_chars(34);
        plugin_text.set_xalign(1.0);
        plugin_text.set_visible(false);
        right_box.append(&plugin_text);

        let plugin_action_label = super::plain_label(&["na-bubble-text"], "");
        plugin_action_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        plugin_action_label.set_single_line_mode(true);
        plugin_action_label.set_width_chars(22);
        plugin_action_label.set_max_width_chars(34);
        plugin_action_label.set_xalign(1.0);
        let plugin_action_btn = gtk4::Button::new();
        plugin_action_btn.set_has_frame(false);
        plugin_action_btn.set_widget_name("na-plugin-activity-action");
        plugin_action_btn.set_css_classes(&["na-plugin-action"]);
        plugin_action_btn.set_cursor_from_name(Some("pointer"));
        plugin_action_btn.set_valign(gtk4::Align::Center);
        plugin_action_btn.set_child(Some(&plugin_action_label));
        plugin_action_btn.set_visible(false);
        let active_plugin_action: Rc<RefCell<Option<ActivePluginAction>>> =
            Rc::new(RefCell::new(None));
        {
            let active_action = active_plugin_action.clone();
            let monitor = monitor.cloned();
            plugin_action_btn.connect_clicked(move |_| {
                crate::app::activate_monitor(monitor.as_ref());
                let target = active_action.borrow().clone();
                if let Some(act) = target {
                    crate::app::dispatch_plugin_action(act.plugin, act.id, act.action);
                }
            });
        }
        right_box.append(&plugin_action_btn);

        let plugin_more_label = super::plain_label(&["na-plugin-more-text"], "");
        let plugin_more_btn = gtk4::Button::new();
        plugin_more_btn.set_has_frame(false);
        plugin_more_btn.set_widget_name("na-plugin-more-btn");
        plugin_more_btn.set_css_classes(&["na-plugin-more"]);
        plugin_more_btn.set_cursor_from_name(Some("pointer"));
        plugin_more_btn.set_valign(gtk4::Align::Center);
        plugin_more_btn.set_child(Some(&plugin_more_label));
        plugin_more_btn.set_visible(false);
        {
            let monitor = monitor.cloned();
            plugin_more_btn.connect_clicked(move |_| {
                crate::app::activate_monitor(monitor.as_ref());
                crate::app::open_plugin_activities();
            });
        }
        right_box.append(&plugin_more_btn);
        let notice_count = label(&["na-bubble-text", "na-pill-count"], "0");
        notice_count.set_visible(false);
        right_box.append(&notice_count);
        let notice_badge = hbox(4);
        notice_badge.add_css_class("na-notice-badge");
        notice_badge.set_valign(gtk4::Align::Center);
        let notice_badge_icon = super::decorative_label(&["na-glyph"], super::notices::BELL);
        let notice_badge_count = label(&["na-pill-count"], "0");
        notice_badge.append(&notice_badge_icon);
        notice_badge.append(&notice_badge_count);
        notice_badge.set_visible(false);
        right_box.append(&notice_badge);

        // One continuous capsule: no spacing between the pieces, so the whole
        // strip (bubbles + notch) reads as a single contiguous black pill.
        let root = hbox(0);
        root.set_halign(gtk4::Align::Fill);
        root.set_valign(gtk4::Align::Fill);
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.append(&left_box);
        root.append(&notch_box);
        root.append(&right_box);

        // The capsule silhouette is drawn in cairo behind the content: convex
        // bottom corners + inverted (concave) top corners = MacBook notch look.
        let flash = Rc::new(Cell::new(0.0));
        let overlay = gtk4::Overlay::new();
        let canvas = gtk4::DrawingArea::new();
        canvas.set_hexpand(true);
        canvas.set_vexpand(true);
        // canvas is the *main* child (painted first, behind the widgets);
        // the content stack is added as an overlay child so chips/text win.
        overlay.set_child(Some(&canvas));
        {
            let flash2 = flash.clone();
            let colors = NotchColors {
                fill,
                accent: flash_color,
                pulse: 0.0,
            };
            canvas.set_draw_func(move |_da, cr, w, h| {
                let (rt, rb) = super::liquid::notch_radii_for(h as f64);
                draw_notch(
                    cr,
                    w as f64,
                    h as f64,
                    rt,
                    rb,
                    NotchColors {
                        pulse: flash2.get(),
                        ..colors
                    },
                );
            });
        }
        overlay.add_overlay(&root);
        win.set_child(Some(&overlay));

        // Click toggles panel except when clicking an active API 2 plugin action or `+N` overflow button.
        let click = GestureClick::new();
        {
            let win_weak = win.downgrade();
            let btn_weak = plugin_action_btn.downgrade();
            let more_weak = plugin_more_btn.downgrade();
            click.connect_pressed(move |g, _n, x, y| {
                if let Some(win) = win_weak.upgrade() {
                    let hit_action = btn_weak
                        .upgrade()
                        .is_some_and(|btn| picked_hits_widget(&win, x, y, &btn));
                    let hit_more = more_weak
                        .upgrade()
                        .is_some_and(|btn| picked_hits_widget(&win, x, y, &btn));
                    if hit_action || hit_more {
                        g.set_state(gtk4::EventSequenceState::Denied);
                    }
                }
            });
        }
        {
            let cb = on_click.clone();
            let monitor = monitor.cloned();
            let win_weak = win.downgrade();
            let btn_weak = plugin_action_btn.downgrade();
            let more_weak = plugin_more_btn.downgrade();
            click.connect_released(move |_g, _n, x, y| {
                if let Some(win) = win_weak.upgrade() {
                    let hit_action = btn_weak
                        .upgrade()
                        .is_some_and(|btn| picked_hits_widget(&win, x, y, &btn));
                    let hit_more = more_weak
                        .upgrade()
                        .is_some_and(|btn| picked_hits_widget(&win, x, y, &btn));
                    if hit_action || hit_more {
                        return;
                    }
                }
                crate::app::activate_monitor(monitor.as_ref());
                if let Some(f) = cb.borrow().as_ref() {
                    f();
                }
            });
        }
        win.add_controller(click);

        // Hover directly on pill expands too, unless pointer targets an interactive
        // API 2 plugin action or `+N` overflow button (so `hover_open = true` never hides it).
        {
            let sh = shared.clone();
            let monitor = monitor.cloned();
            let win_weak = win.downgrade();
            let btn_weak = plugin_action_btn.downgrade();
            let more_weak = plugin_more_btn.downgrade();
            let notch_weak = notch_box.downgrade();
            let motion = EventControllerMotion::new();
            {
                let sh = sh.clone();
                let monitor = monitor.clone();
                let win_weak = win_weak.clone();
                let btn_weak = btn_weak.clone();
                let more_weak = more_weak.clone();
                let notch_weak = notch_weak.clone();
                motion.connect_enter(move |_m, x, y| {
                    crate::app::activate_monitor(monitor.as_ref());
                    crate::app::surface_pointer_enter();
                    let right_interactive_visible =
                        btn_weak.upgrade().is_some_and(|btn| btn.is_visible())
                            || more_weak.upgrade().is_some_and(|btn| btn.is_visible());
                    let over_right_interactive = win_weak.upgrade().is_some_and(|win| {
                        btn_weak
                            .upgrade()
                            .is_some_and(|btn| picked_hits_widget(&win, x, y, &btn))
                            || more_weak
                                .upgrade()
                                .is_some_and(|btn| picked_hits_widget(&win, x, y, &btn))
                    });
                    let over_notch = win_weak
                        .upgrade()
                        .zip(notch_weak.upgrade())
                        .is_some_and(|(win, notch)| picked_hits_widget(&win, x, y, &notch));
                    if should_hover_expand_pill(
                        sh.expanded.get(),
                        sh.fullscreen_hide.get(),
                        sh.hover_enabled(),
                        right_interactive_visible,
                        over_right_interactive,
                        over_notch,
                    ) {
                        sh.expand_now();
                    }
                });
            }
            {
                let sh = sh.clone();
                let win_weak = win_weak.clone();
                let btn_weak = btn_weak.clone();
                let more_weak = more_weak.clone();
                motion.connect_motion(move |_m, x, y| {
                    let Some(win) = win_weak.upgrade() else {
                        return;
                    };
                    let right_interactive_visible =
                        btn_weak.upgrade().is_some_and(|btn| btn.is_visible())
                            || more_weak.upgrade().is_some_and(|btn| btn.is_visible());
                    let over_right_interactive = btn_weak
                        .upgrade()
                        .is_some_and(|btn| picked_hits_widget(&win, x, y, &btn))
                        || more_weak
                            .upgrade()
                            .is_some_and(|btn| picked_hits_widget(&win, x, y, &btn));
                    let over_notch = notch_weak
                        .upgrade()
                        .is_some_and(|notch| picked_hits_widget(&win, x, y, &notch));
                    if should_hover_expand_pill(
                        sh.expanded.get(),
                        sh.fullscreen_hide.get(),
                        sh.hover_enabled(),
                        right_interactive_visible,
                        over_right_interactive,
                        over_notch,
                    ) && over_notch
                    {
                        sh.expand_now();
                    }
                });
            }
            {
                let sh = sh.clone();
                let win_weak = win_weak.clone();
                motion.connect_leave(move |_m| {
                    // When the pill hides because the panel expanded (e.g. clicking `+N` on the
                    // far right ear), Wayland emits pointer leave on the pill surface. Never let
                    // that synthetic leave collapse the newly opened panel (which owns its own motion).
                    let hidden = win_weak.upgrade().is_none_or(|w| !w.is_visible());
                    if hidden || sh.expanded.get() {
                        return;
                    }
                    crate::app::surface_pointer_leave();
                });
            }
            win.add_controller(motion);
        }
        if shared.cfg.borrow().features.shelf {
            super::panel::attach_file_drop(&win);
        }

        let costume = Rc::new(RefCell::new(None));
        let costume_hidden = costume.clone();
        win.connect_hide(move |_| {
            costume_hidden.borrow_mut().take();
        });
        let p = Self {
            win,
            canvas,
            root,
            left_box,
            mid_box: notch_box,
            right_box,
            clock_label,
            timer_icon,
            timer_count,
            media_art,
            media_icon,
            media_title,
            files_icon,
            files_count,
            files_pile,
            plugin_icon,
            plugin_text,
            plugin_action_btn,
            plugin_action_label,
            plugin_more_btn,
            plugin_more_label,
            active_plugin_action,
            notice_icon,
            notice_count,
            notice_badge,
            notice_badge_icon,
            notice_badge_count,
            last_pile: RefCell::new(String::new()),
            flash,
            flash_vel: Rc::new(Cell::new(0.0)),
            flash_tick: Rc::new(Cell::new(None)),
            w_cur: Rc::new(Cell::new(base_w as f64)),
            w_vel: Rc::new(Cell::new(0.0)),
            w_target: Rc::new(Cell::new(base_w as f64)),
            h_cur: Rc::new(Cell::new(PILL_H as f64)),
            h_vel: Rc::new(Cell::new(0.0)),
            h_target: Rc::new(Cell::new(PILL_H as f64)),
            w_tick: Rc::new(Cell::new(None)),
            last_art_path: RefCell::new(None),
            last_mood: Cell::new(Mood::None),
            base_w,
            show_clock,
            costume,
        };
        p.win.present();
        p.tick();
        p.update_media();
        p
    }

    /// Refresh clock + decide which bubbles wrap the notch, then resize the
    /// window to exactly notch width + whatever is active. Called every second
    /// and whenever media/shelf change.
    pub fn tick(&self) {
        super::with_shared(|sh| {
            let fmt = sh.cfg.borrow().clock.format.clone();
            self.clock_label
                .set_text(&crate::timefmt::strftime_local(super::now_secs(), &fmt));
            let mood = self.update_mood(sh);
            self.last_mood.set(mood);
            self.relayout();
        });
    }

    pub fn update_media(&self) {
        super::with_shared(|sh| {
            let st = sh.media.borrow().clone();
            match st {
                Some(st) => {
                    if let Some(path) = st.art_path.clone() {
                        if self.last_art_path.borrow().as_deref() != Some(path.as_str()) {
                            *self.last_art_path.borrow_mut() = Some(path.clone());
                            while let Some(c) = self.media_art.first_child() {
                                self.media_art.remove(&c);
                            }
                            if let Ok(tex) =
                                gdk::Texture::from_filename(std::path::Path::new(&path))
                            {
                                let img = gtk4::Image::from_paintable(Some(&tex));
                                img.set_pixel_size(PILL_ART_PX);
                                img.set_hexpand(false);
                                img.set_vexpand(false);
                                self.media_art.append(&img);
                                self.media_art.set_visible(true);
                            }
                        }
                    } else {
                        self.media_art.set_visible(false);
                    }
                }
                None => {
                    *self.last_art_path.borrow_mut() = None;
                    while let Some(c) = self.media_art.first_child() {
                        self.media_art.remove(&c);
                    }
                    self.media_art.set_visible(false);
                }
            }
            let mood = self.update_mood(sh);
            self.last_mood.set(mood);
            self.relayout();
        });
    }

    /// Decide which content pair is live. One pair at a time by priority:
    /// timer done > running timer > urgent plugin activity (priority 50+) >
    /// files on the shelf > playing music > other plugin activity.
    fn update_mood(&self, sh: &Rc<Shared>) -> Mood {
        let features = sh.cfg.borrow().features.clone();
        let timer = sh.timer.borrow();
        let media = sh.media.borrow();
        let count = sh.shelf.borrow().items().len();

        let done_on = features.timer && sh.timer_done_until.get() > super::now_secs();
        let timer_on = features.timer && timer.as_ref().is_some_and(|t| t.remaining_secs() > 0);
        let music_on = features.media && media.as_ref().is_some_and(|s| s.playing);
        let files_on = features.shelf && count > 0;
        let headline = if features.plugins {
            sh.plugins.borrow().headline(super::now_secs())
        } else {
            None
        };
        let plugin_urgent = headline.as_ref().is_some_and(|h| h.priority >= 50);
        let (notice_n, dnd) = {
            let inbox = sh.notices.borrow();
            (inbox.len(), inbox.dnd())
        };

        let mood = if done_on {
            Mood::Done
        } else if timer_on {
            Mood::Timer
        } else if plugin_urgent {
            Mood::Plugin
        } else if files_on {
            Mood::Files
        } else if music_on {
            Mood::Media
        } else if headline.is_some() {
            Mood::Plugin
        } else if notice_n > 0 {
            Mood::Notices
        } else {
            Mood::None
        };
        let bell = if dnd {
            super::notices::BELL_OFF
        } else {
            super::notices::BELL
        };
        let notice_label = if notice_n > 99 {
            "99+".to_string()
        } else {
            notice_n.to_string()
        };
        super::set_label_text(&self.notice_icon, bell);
        super::set_label_text(&self.notice_count, &notice_label);
        super::set_label_text(&self.notice_badge_icon, bell);
        super::set_label_text(&self.notice_badge_count, &notice_label);
        let notice_desc = match (notice_n, dnd) {
            (1, true) => "1 notification, do not disturb".to_string(),
            (1, false) => "1 notification".to_string(),
            (n, true) => format!("{n} notifications, do not disturb"),
            (n, false) => format!("{n} notifications"),
        };
        super::describe(&self.notice_count, &notice_desc);
        super::describe(&self.notice_badge, &notice_desc);
        self.notice_icon.set_visible(mood == Mood::Notices);
        self.notice_count.set_visible(mood == Mood::Notices);
        self.notice_badge
            .set_visible(notice_n > 0 && !matches!(mood, Mood::Notices | Mood::None));
        let mut plugin_has_action = false;
        let mut plugin_more = 0usize;
        if mood == Mood::Plugin {
            if let Some(h) = headline.as_ref() {
                super::set_label_text(&self.plugin_icon, &h.icon);
                plugin_more = h.more;
                if let Some(action) = h.action.as_ref() {
                    plugin_has_action = true;
                    super::set_label_text(&self.plugin_action_label, &h.text);
                    let desc = plugin_action_accessible_label(&h.stable_label, h.more, action);
                    super::describe(&self.plugin_action_btn, &desc);
                    *self.active_plugin_action.borrow_mut() = Some(ActivePluginAction {
                        plugin: h.plugin.clone(),
                        id: h.id.clone(),
                        action: action.clone(),
                    });
                } else {
                    super::set_label_text(&self.plugin_text, &h.text);
                    let plugin_desc = plugin_base_accessible_label(&h.stable_label, h.more);
                    super::describe(&self.plugin_text, &plugin_desc);
                    *self.active_plugin_action.borrow_mut() = None;
                }
                if h.more > 0 {
                    super::set_label_text(&self.plugin_more_label, &format!("+{}", h.more));
                    let more_desc = plugin_more_accessible_label(h.more);
                    super::describe(&self.plugin_more_btn, &more_desc);
                }
            } else {
                *self.active_plugin_action.borrow_mut() = None;
            }
        } else if self.active_plugin_action.borrow().is_some() {
            *self.active_plugin_action.borrow_mut() = None;
        }

        if let Some(secs) = timer.as_ref().map(|t| t.remaining_secs()) {
            self.timer_count.set_text(&fmt_mmss(secs));
        }
        if mood == Mood::Done {
            self.timer_count.set_text("Done");
        }
        if mood == Mood::Files {
            self.files_count.set_text(&format!("{}", count.min(99)));
            self.rebuild_pile(sh);
        } else if !self.last_pile.borrow().is_empty() {
            *self.last_pile.borrow_mut() = String::new();
            while let Some(c) = self.files_pile.first_child() {
                self.files_pile.remove(&c);
            }
        }
        if mood == Mood::Media {
            if let Some(st) = media.as_ref() {
                let t = if st.title.is_empty() {
                    st.player.as_str()
                } else {
                    st.title.as_str()
                };
                self.media_title.set_text(t);
            }
        }

        let live = mood != Mood::None;
        let has_art = mood == Mood::Media && self.last_art_path.borrow().is_some();
        self.media_icon.set_visible(mood == Mood::Media && !has_art);
        self.media_art.set_visible(has_art);
        self.media_art.set_size_request(PILL_ART_PX, PILL_ART_PX);
        if live {
            self.root.add_css_class("na-pill-live");
        } else {
            self.root.remove_css_class("na-pill-live");
        }

        self.left_box.set_visible(live);
        self.right_box.set_visible(live);
        let timer_page = matches!(mood, Mood::Timer | Mood::Done);
        self.timer_icon.set_visible(timer_page);
        self.timer_count.set_visible(timer_page);
        self.media_title.set_visible(mood == Mood::Media);
        let pile_on = mood == Mood::Files && self.files_pile.first_child().is_some();
        self.files_icon.set_visible(mood == Mood::Files && !pile_on);
        self.files_pile.set_visible(pile_on);
        self.files_count.set_visible(mood == Mood::Files);
        self.plugin_icon.set_visible(mood == Mood::Plugin);
        self.plugin_text
            .set_visible(mood == Mood::Plugin && !plugin_has_action);
        self.plugin_action_btn
            .set_visible(mood == Mood::Plugin && plugin_has_action);
        self.plugin_more_btn
            .set_visible(mood == Mood::Plugin && plugin_more > 0);

        // Camera hole stays `base_w` in the center. Live content lives on
        // the ears so a physical notch does not eat the countdown.
        self.mid_box
            .set_size_request(self.base_w, if live { LIVE_H } else { PILL_H });
        self.mid_box.set_hexpand(live);
        self.clock_label
            .set_visible(self.show_clock && mood == Mood::None);
        mood
    }

    fn rebuild_pile(&self, sh: &Rc<Shared>) {
        let items = sh.shelf.borrow().items().to_vec();
        let key: String = items.iter().rev().take(3).map(|i| i.id.as_str()).collect();
        if *self.last_pile.borrow() == key {
            return;
        }
        *self.last_pile.borrow_mut() = key;
        while let Some(c) = self.files_pile.first_child() {
            self.files_pile.remove(&c);
        }
        let size = 28;
        let pile = gtk4::Overlay::new();
        for (i, item) in items.iter().rev().take(3).enumerate() {
            let shot = mini_thumb(item, size);
            shot.set_halign(gtk4::Align::Start);
            shot.set_margin_start(i as i32 * 16);
            if i == 0 {
                pile.set_child(Some(&shot));
            } else {
                // Overlap without negative margins: every thumbnail contributes
                // its real size and positive offset to the stack's measurement.
                pile.add_overlay(&shot);
                pile.set_measure_overlay(&shot, true);
            }
        }
        if !items.is_empty() {
            self.files_pile.append(&pile);
        }
    }

    /// Pulse the pill (timer finished, …). The cairo silhouette springs
    /// toward the accent color and back, so the flash follows the capsule.
    pub fn flash(&self) {
        self.flash.set(1.0);
        self.flash_vel.set(0.0);
        let flash = self.flash.clone();
        let vel = self.flash_vel.clone();
        let slot = self.flash_tick.clone();
        let canvas = self.canvas.clone();
        canvas.queue_draw();
        let canvas2 = canvas.clone();
        motion::drive(&slot, &canvas, move |dt| {
            let (p, v) = Spring::SNAP.step(flash.get(), vel.get(), 0.0, dt);
            flash.set(p);
            vel.set(v);
            canvas2.queue_draw();
            if Spring::SNAP.settled(p, v, 0.0) {
                flash.set(0.0);
                vel.set(0.0);
                canvas2.queue_draw();
                false
            } else {
                true
            }
        });
    }

    fn min_w_for(&self, mood: Mood) -> i32 {
        // Ears have to clear the physical camera. Idle fills the notch;
        // live adds ~140px a side so "25:00" sits on the bezel, not in the hole.
        let ears = match mood {
            Mood::None => 0,
            Mood::Timer | Mood::Done => 280,
            Mood::Media | Mood::Plugin => 460,
            Mood::Files | Mood::Notices => 240,
        };
        let ears = if self.plugin_more_btn.is_visible() {
            ears + 72
        } else {
            ears
        };
        let ears = if self.notice_badge.is_visible() {
            ears + 70
        } else {
            ears
        };
        match mood {
            Mood::None => self.base_w,
            _ => (self.base_w + ears).max(560),
        }
    }

    fn h_for(mood: Mood) -> i32 {
        if mood == Mood::None {
            PILL_H
        } else {
            LIVE_H
        }
    }

    fn apply_size(&self, w: i32, h: i32) {
        apply_size(&self.win, &self.root, w, h);
    }

    /// Spring the window so live activities actually fit — wider and twice as tall.
    fn relayout(&self) {
        let mood = self.last_mood.get();
        let min = self.min_w_for(mood);
        let w_tgt = min as f64;
        let h_tgt = Self::h_for(mood) as f64;
        let w_ok =
            (self.w_target.get() - w_tgt).abs() < 2.0 && (self.w_cur.get() - w_tgt).abs() < 1.0;
        let h_ok =
            (self.h_target.get() - h_tgt).abs() < 2.0 && (self.h_cur.get() - h_tgt).abs() < 1.0;
        if w_ok && h_ok {
            return;
        }
        self.w_target.set(w_tgt);
        self.h_target.set(h_tgt);
        if (self.w_cur.get() - w_tgt).abs() < 1.0 && (self.h_cur.get() - h_tgt).abs() < 1.0 {
            self.apply_size(w_tgt as i32, h_tgt as i32);
            return;
        }
        let w_cur = self.w_cur.clone();
        let w_vel = self.w_vel.clone();
        let w_target = self.w_target.clone();
        let h_cur = self.h_cur.clone();
        let h_vel = self.h_vel.clone();
        let h_target = self.h_target.clone();
        let slot = self.w_tick.clone();
        let win = self.win.clone();
        let win_tick = win.clone();
        let root = self.root.clone();
        motion::drive(&slot, &win_tick, move |dt| {
            let wt = w_target.get();
            let ht = h_target.get();
            let (pw, vw) = Spring::SNAP.step(w_cur.get(), w_vel.get(), wt, dt);
            let (ph, vh) = Spring::SNAP.step(h_cur.get(), h_vel.get(), ht, dt);
            w_cur.set(pw);
            w_vel.set(vw);
            h_cur.set(ph);
            h_vel.set(vh);
            apply_size(&win, &root, pw.round() as i32, ph.round() as i32);
            let w_done = Spring::SNAP.settled(pw, vw, wt);
            let h_done = Spring::SNAP.settled(ph, vh, ht);
            if w_done && h_done {
                w_cur.set(wt);
                w_vel.set(0.0);
                h_cur.set(ht);
                h_vel.set(0.0);
                apply_size(&win, &root, wt.round() as i32, ht.round() as i32);
                false
            } else {
                true
            }
        });
    }
}

fn mini_thumb(item: &crate::shelf_store::ShelfItem, size: i32) -> gtk4::Box {
    let wrap = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    wrap.set_css_classes(&["na-pile-shot"]);
    wrap.set_size_request(size, size);
    wrap.set_overflow(gtk4::Overflow::Hidden);
    wrap.set_valign(gtk4::Align::Center);
    if (item.kind == "image" || item.mime.starts_with("image/")) && !item.path.is_empty() {
        if let Ok(pixbuf) =
            gtk4::gdk_pixbuf::Pixbuf::from_file_at_scale(&item.path, size * 2, size * 2, true)
        {
            let tex = gdk::Texture::for_pixbuf(&pixbuf);
            let pic = gtk4::Picture::for_paintable(&tex);
            pic.set_size_request(size, size);
            pic.set_content_fit(gtk4::ContentFit::Cover);
            wrap.append(&pic);
            return wrap;
        }
    }
    let glyph = match item.mime.as_str() {
        m if m.starts_with("image/") => super::g::IMAGE,
        m if m.starts_with("text/") => super::g::TEXT,
        _ if item.kind == "text" => super::g::TEXT,
        _ => super::g::FILE,
    };
    let l = label(&["na-glyph"], glyph);
    l.set_halign(gtk4::Align::Center);
    l.set_hexpand(true);
    wrap.append(&l);
    wrap
}

fn apply_size(win: &ApplicationWindow, root: &gtk4::Box, w: i32, h: i32) {
    let w = w.max(1);
    let h = h.max(1);
    win.set_default_size(w, h);
    win.set_size_request(w, h);
    win.set_width_request(w);
    win.set_height_request(h);
    root.set_width_request(w);
    root.set_height_request(h);
    win.queue_draw();
    win.queue_resize();
}

/// Draw the notch silhouette, matching the canonical macOS "dynamic island /
/// notch" shape: the top edge is the widest line (flush with the screen top),
/// its corners cut away by concave ear curves; the side walls stay straight
/// and inset; the bottom corners round outward and the bottom edge pulls in,
/// so the pill tapers toward a narrow rounded base.
struct NotchColors {
    fill: (u8, u8, u8),
    accent: (u8, u8, u8),
    pulse: f64,
}

fn draw_notch(cr: &gtk4::cairo::Context, w: f64, h: f64, rt: f64, rb: f64, colors: NotchColors) {
    let p = colors.pulse.clamp(0.0, 1.0);
    let r = colors.fill.0 as f64 * (1.0 - p) + colors.accent.0 as f64 * p;
    let g = colors.fill.1 as f64 * (1.0 - p) + colors.accent.1 as f64 * p;
    let b = colors.fill.2 as f64 * (1.0 - p) + colors.accent.2 as f64 * p;

    if w < 2.0 * (rt + rb) + 4.0 || h < rt + rb + 2.0 {
        cr.set_source_rgb(r / 255.0, g / 255.0, b / 255.0);
        let _ = cr.paint();
        return;
    }

    super::liquid::path_notch(cr, 0.0, 0.0, w, h, rt, rb);
    cr.set_source_rgb(r / 255.0, g / 255.0, b / 255.0);
    let _ = cr.fill();
}

#[allow(dead_code)]
fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

impl Shared {
    pub fn hover_enabled(&self) -> bool {
        self.cfg.borrow().behavior.hover_open
    }
    pub fn expand_now(&self) {
        if let Some(f) = self.expand_all_cb.borrow().as_ref() {
            f();
        }
    }
}

impl Drop for PillUi {
    fn drop(&mut self) {
        self.costume.borrow_mut().take();
        if let Some(tick) = self.flash_tick.take() {
            tick.remove();
        }
        if let Some(tick) = self.w_tick.take() {
            tick.remove();
        }
        self.win.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::protocol::Action;

    #[test]
    fn pill_click_dispatches_action_or_opens_activities_only_when_plugin_mood_is_frontmost() {
        let act = ActivePluginAction {
            plugin: "t3-live".into(),
            id: "run-1".into(),
            action: Action::Invoke {
                token: "focus-1".into(),
            },
        };
        assert_eq!(
            decide_pill_click(Mood::Plugin, false, true, true, true, false, 0, Some(&act)),
            ClickDecision::Dispatch(act.clone())
        );
        // Clicking `+N` when more > 0 opens the multi-activity view (even when headline also has an action).
        assert_eq!(
            decide_pill_click(Mood::Plugin, false, true, true, false, true, 2, Some(&act)),
            ClickDecision::OpenActivities
        );
        assert_eq!(
            decide_pill_click(Mood::Plugin, false, true, true, true, true, 2, Some(&act)),
            ClickDecision::OpenActivities
        );
        // Clicking hidden `+N` when more == 0 never opens activities; falls back to TogglePanel.
        assert_eq!(
            decide_pill_click(Mood::Plugin, false, true, true, false, true, 0, None),
            ClickDecision::TogglePanel
        );

        // Non-Plugin moods preempting the island MUST always toggle the panel, never fire hidden actions or +N.
        for preempting in [
            Mood::None,
            Mood::Done,
            Mood::Timer,
            Mood::Media,
            Mood::Files,
            Mood::Notices,
        ] {
            assert_eq!(
                decide_pill_click(preempting, false, true, true, true, false, 2, Some(&act)),
                ClickDecision::TogglePanel,
                "mood {preempting:?} must not dispatch hidden plugin action"
            );
            assert_eq!(
                decide_pill_click(preempting, false, true, true, false, true, 2, Some(&act)),
                ClickDecision::TogglePanel,
                "mood {preempting:?} must not trigger hidden +N overflow"
            );
        }

        // Expanded panel, disabled plugins feature, missing action, notch click, or non-primary button -> TogglePanel.
        assert_eq!(
            decide_pill_click(Mood::Plugin, true, true, true, true, false, 2, Some(&act)),
            ClickDecision::TogglePanel
        );
        assert_eq!(
            decide_pill_click(Mood::Plugin, false, false, true, false, true, 2, Some(&act)),
            ClickDecision::TogglePanel
        );
        assert_eq!(
            decide_pill_click(Mood::Plugin, false, true, false, false, true, 2, Some(&act)),
            ClickDecision::TogglePanel
        );
        assert_eq!(
            decide_pill_click(Mood::Plugin, false, true, true, false, false, 2, Some(&act)),
            ClickDecision::TogglePanel
        );
        assert_eq!(
            decide_pill_click(Mood::Plugin, false, true, true, true, false, 0, None),
            ClickDecision::TogglePanel
        );

        // Hover guard: right-ear interactive widgets (+N or action) suppress hover-open off-notch.
        assert!(!should_hover_expand_pill(
            false, false, true, true, true, false
        ));
        assert!(!should_hover_expand_pill(
            false, false, true, true, false, false
        ));
        assert!(should_hover_expand_pill(
            false, false, true, true, false, true
        ));
        assert!(should_hover_expand_pill(
            false, false, true, false, false, false
        ));
        assert!(!should_hover_expand_pill(
            true, false, true, false, false, true
        ));
        assert!(!should_hover_expand_pill(
            false, true, true, false, false, true
        ));
        assert!(!should_hover_expand_pill(
            false, false, false, false, false, true
        ));
    }

    #[test]
    fn pill_action_and_more_accessible_labels_are_plain_text_and_exclude_1hz_ticker() {
        let url_label = plugin_action_accessible_label(
            "CI failed · naarchy #12",
            2,
            &Action::Url("https://github.com/michaelmonetized/naarchy".into()),
        );
        assert!(url_label.contains("CI failed · naarchy #12"));
        assert!(url_label.contains("2 more activities"));
        assert!(url_label.contains("open link (github.com)"));

        let single_more = plugin_base_accessible_label("t3-live", 1);
        assert!(single_more.contains("1 more activity"));

        let inv_label = plugin_action_accessible_label(
            "t3-live · needs approval",
            0,
            &Action::Invoke {
                token: "focus-9".into(),
            },
        );
        assert!(inv_label.contains("t3-live · needs approval"));
        assert!(inv_label.contains("run plugin action"));

        assert_eq!(
            plugin_more_accessible_label(1),
            "Show all 2 active plugin activities"
        );
        assert_eq!(
            plugin_more_accessible_label(4),
            "Show all 5 active plugin activities"
        );
    }
}
