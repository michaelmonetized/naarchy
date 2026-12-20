use super::calendar::CalendarPage;
use super::clipview::ClipPage;
use super::drawer::DrawerPage;
use super::home::HomePage;
use super::liquid::{self, DOCK_RESERVE};
use super::motion::{self, Spring};
use super::plugins_view::PluginsPage;
use super::shelfview::ShelfPage;
use super::{g, hbox, label, vbox, Shared, Tab};
use gtk4::prelude::*;
use gtk4::{gdk, glib, ApplicationWindow, DropTarget, Stack, ToggleButton};
use std::cell::Cell;
use std::rc::Rc;

pub struct PanelUi {
    pub win: ApplicationWindow,
    stack: Stack,
    dock: gtk4::Box,
    dock_wrap: gtk4::Box,
    content: gtk4::Box,
    bg: gtk4::DrawingArea,
    dock_buttons: Vec<(Tab, ToggleButton)>,
    pointer_flag: Rc<Cell<bool>>,
    collapse_src: Rc<Cell<Option<glib::SourceId>>>,
    progress: Rc<Cell<f64>>,
    vel: Rc<Cell<f64>>,
    target: Rc<Cell<f64>>,
    tick: Rc<Cell<Option<gtk4::TickCallbackId>>>,
    home_page: Rc<HomePage>,
    shelf_page: Rc<ShelfPage>,
    clip_page: Rc<ClipPage>,
    drawer_page: Rc<DrawerPage>,
    cal_page: Rc<CalendarPage>,
    plugins_page: Rc<PluginsPage>,
    drop_revealer: gtk4::Revealer,
}

impl PanelUi {
    pub fn build(
        app: &gtk4::Application,
        shared: &Rc<Shared>,
        monitor: Option<&gdk::Monitor>,
    ) -> Self {
        let (content_w, h) = {
            let c = shared.cfg.borrow();
            (c.appearance.panel_width, c.appearance.panel_height)
        };
        // Extra width is gutter around the card so the shadow doesn't clip.
        let w = ((content_w as f64) * super::liquid::PANEL_WINDOW_SCALE).round() as i32;

        let win = ApplicationWindow::builder()
            .application(app)
            .title("naarchy-panel")
            .decorated(false)
            .resizable(false)
            .default_width(w)
            .default_height(h)
            .build();
        super::setup_layer_with(&win, monitor, gtk4_layer_shell::Layer::Top);
        win.set_width_request(w);
        win.set_height_request(h);
        win.set_visible(false);

        let progress = Rc::new(Cell::new(0.0));
        let vel = Rc::new(Cell::new(0.0));
        let target = Rc::new(Cell::new(0.0));
        let tick = Rc::new(Cell::new(None));

        let bg = gtk4::DrawingArea::new();
        bg.set_hexpand(true);
        bg.set_vexpand(true);
        {
            let progress = progress.clone();
            bg.set_draw_func(move |_da, cr, w, h| {
                let (fill, alpha) = super::with_shared(|sh| {
                    let pal = sh.palette();
                    let fill = crate::theme::hex_triple(&pal.bg).unwrap_or((10, 10, 15));
                    let alpha = sh.cfg.borrow().appearance.opacity;
                    (fill, alpha)
                })
                .unwrap_or(((10, 10, 15), 0.92));
                let cap = liquid::geom(w as f64, h as f64, progress.get(), DOCK_RESERVE);
                liquid::draw(cr, cap, fill, alpha);
            });
        }

        let content = vbox(0);
        content.set_margin_top((super::liquid::NOTCH_H as i32) + 10);
        content.set_margin_start(28);
        content.set_margin_end(28);
        content.set_margin_bottom(liquid::EDGE_GUTTER as i32 + 8);
        content.set_hexpand(false);
        content.set_halign(gtk4::Align::Center);
        content.set_width_request(content_w);
        content.set_vexpand(true);
        content.set_opacity(0.0);

        let home_page = Rc::new(HomePage::build(shared));
        let shelf_page = Rc::new(ShelfPage::build(shared));
        let clip_page = Rc::new(ClipPage::build(shared));
        let drawer_page = Rc::new(DrawerPage::build(shared));
        let cal_page = Rc::new(CalendarPage::new(shared));
        let plugins_page = Rc::new(PluginsPage::build(app, shared));

        let stack = Stack::new();
        stack.set_transition_type(gtk4::StackTransitionType::Crossfade);
        stack.set_transition_duration(if motion::reduced() { 0 } else { 180 });
        stack.set_vhomogeneous(false);
        stack.set_vexpand(true);
        let first = ToggleButton::new();

        let mut dock_buttons = Vec::new();
        let dock = hbox(4);
        dock.set_css_classes(&["na-dock"]);
        dock.set_halign(gtk4::Align::Center);
        dock.set_valign(gtk4::Align::Center);
        dock.set_opacity(0.0);
        let dock_wrap = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        dock_wrap.set_halign(gtk4::Align::Center);
        dock_wrap.set_margin_bottom(14);
        dock_wrap.set_margin_top(4);
        dock_wrap.set_opacity(0.0);
        {
            let tabs: Vec<Tab> = Tab::all()
                .into_iter()
                .filter(|t| match t {
                    Tab::Home => true,
                    Tab::Inbox => shared.cfg.borrow().features.shelf,
                    Tab::Clipboard => shared.cfg.borrow().features.clipboard,
                    Tab::Widgets => true,
                    Tab::Calendar => shared.cfg.borrow().features.calendar,
                    Tab::Plugins => shared.cfg.borrow().features.plugins,
                })
                .collect();
            let mut first_used = false;
            for t in &tabs {
                let add = match t {
                    Tab::Home => Some(("home", home_page.root())),
                    Tab::Inbox => shared
                        .cfg
                        .borrow()
                        .features
                        .shelf
                        .then(|| ("inbox", shelf_page.root())),
                    Tab::Clipboard => shared
                        .cfg
                        .borrow()
                        .features
                        .clipboard
                        .then(|| ("clip", clip_page.root())),
                    Tab::Widgets => Some(("widgets", drawer_page.root())),
                    Tab::Calendar => shared
                        .cfg
                        .borrow()
                        .features
                        .calendar
                        .then(|| ("cal", cal_page.root())),
                    Tab::Plugins => shared
                        .cfg
                        .borrow()
                        .features
                        .plugins
                        .then(|| ("plugins", plugins_page.root())),
                };
                if let Some((name, page_box)) = add {
                    stack.add_titled(page_box, Some(name), t.label());
                }
            }

            let mut plugins_dock_btn: Option<ToggleButton> = None;
            for t in &tabs {
                let (glyph, tip) = match t {
                    Tab::Home => (g::HOME, "Home"),
                    Tab::Inbox => (g::INBOX, "Inbox"),
                    Tab::Clipboard => (g::CLIP, "Clipboard"),
                    Tab::Widgets => (g::GRID, "Widgets"),
                    Tab::Calendar => (g::CAL, "Calendar"),
                    Tab::Plugins => (g::PUZZLE, "Live plugin activities"),
                };
                let b = if !first_used {
                    first_used = true;
                    first.clone()
                } else {
                    let nb = gtk4::ToggleButton::new();
                    nb.set_group(Some(&first));
                    nb
                };
                b.set_css_classes(&["na-dock-btn"]);
                let l = label(&["na-dock-glyph"], glyph);
                let dock_item = hbox(6);
                dock_item.set_margin_start(9);
                dock_item.set_margin_end(9);
                dock_item.append(&l);
                dock_item.append(&label(&["na-dock-label"], t.label()));
                b.set_child(Some(&dock_item));
                super::describe(&b, tip);
                if *t == Tab::Plugins {
                    b.set_visible(false);
                    plugins_dock_btn = Some(b.clone());
                }
                dock.append(&b);
                dock_buttons.push((*t, b));
            }

            for (t, b) in &dock_buttons {
                let sh = shared.clone();
                let stack2 = stack.clone();
                let clips = clip_page.clone();
                let plugins_view = plugins_page.clone();
                let plugins_btn_weak = plugins_dock_btn.as_ref().map(ToggleButton::downgrade);
                let win_weak = win.downgrade();
                let dock_wrap_weak = dock_wrap.downgrade();
                let target_ref = target.clone();
                let progress_ref = progress.clone();
                let t2 = *t;
                b.connect_toggled(move |btn| {
                    if btn.is_active() {
                        sh.tab.set(t2);
                        stack2.set_visible_child_name(tab_name(t2));
                        if t2 == Tab::Clipboard {
                            clips.reload(None);
                        } else if t2 == Tab::Plugins {
                            plugins_view.reload(&sh);
                        }
                        if let Some(pbtn) =
                            plugins_btn_weak.as_ref().and_then(glib::WeakRef::upgrade)
                        {
                            let want = sh.cfg.borrow().features.plugins
                                && (sh.plugins.borrow().activity_count() > 0 || t2 == Tab::Plugins);
                            if pbtn.is_visible() != want {
                                pbtn.set_visible(want);
                                schedule_input_region_refresh(
                                    &win_weak,
                                    &dock_wrap_weak,
                                    &target_ref,
                                    &progress_ref,
                                );
                            }
                        }
                        crate::app::poke_panels();
                    }
                });
            }

            let outer_sc = gtk4::ScrolledWindow::builder()
                .hscrollbar_policy(gtk4::PolicyType::Never)
                .vscrollbar_policy(gtk4::PolicyType::Automatic)
                .vexpand(true)
                .overlay_scrolling(true)
                .build();
            outer_sc.set_css_classes(&["na-scroll"]);
            outer_sc.set_child(Some(&stack));
            content.append(&outer_sc);
        }

        dock_wrap.append(&dock);
        // Preferences stay available without leaving the desktop flow.
        {
            let settings = crate::ui::glyph_btn(&["na-dock-btn", "na-settings-btn"], g::SETTINGS);
            super::describe(&settings, "Settings");
            // ensure pointer cursor not text caret
            settings.set_cursor(gdk::Cursor::from_name("pointer", None).as_ref());
            settings.set_focusable(true);
            let app = app.clone();
            settings.connect_clicked(move |_| {
                super::preferences::show(&app);
            });
            dock_wrap.append(&settings);
        }

        let shell = vbox(0);
        shell.set_hexpand(true);
        shell.set_vexpand(true);
        shell.append(&content);
        shell.append(&dock_wrap);

        let drop_box = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        drop_box.set_css_classes(&["na-drop-veil"]);
        drop_box.set_hexpand(true);
        drop_box.set_vexpand(true);
        drop_box.set_halign(gtk4::Align::Fill);
        drop_box.set_valign(gtk4::Align::Fill);
        drop_box.set_homogeneous(false);
        {
            let inner = super::vbox(8);
            inner.set_halign(gtk4::Align::Center);
            inner.set_valign(gtk4::Align::Center);
            inner.set_vexpand(true);
            let ic = label(&["na-widget-glyph", "lg"], g::INBOX);
            ic.set_halign(gtk4::Align::Center);
            let hint = label(&["na-drop-veil-label"], "Drop to Inbox");
            hint.set_halign(gtk4::Align::Center);
            inner.append(&ic);
            inner.append(&hint);
            drop_box.append(&inner);
        }
        let drop_revealer = gtk4::Revealer::new();
        drop_revealer.set_transition_type(gtk4::RevealerTransitionType::Crossfade);
        drop_revealer.set_transition_duration(if super::motion::reduced() { 0 } else { 180 });
        drop_revealer.set_reveal_child(false);
        drop_revealer.set_can_target(false);
        drop_revealer.set_hexpand(true);
        drop_revealer.set_vexpand(true);
        drop_revealer.set_halign(gtk4::Align::Fill);
        drop_revealer.set_valign(gtk4::Align::Fill);
        drop_revealer.set_margin_top((super::liquid::NOTCH_H as i32) + 10);
        drop_revealer.set_margin_bottom(DOCK_RESERVE as i32);
        drop_revealer.set_margin_start(28);
        drop_revealer.set_margin_end(28);
        drop_revealer.set_child(Some(&drop_box));

        let overlay = gtk4::Overlay::new();
        overlay.set_child(Some(&bg));
        overlay.add_overlay(&shell);
        overlay.add_overlay(&drop_revealer);
        win.set_child(Some(&overlay));
        if shared.cfg.borrow().features.shelf {
            attach_file_drop(&win);
            attach_file_drop(home_page.root());
            attach_file_drop(shelf_page.root());
            attach_file_drop(clip_page.root());
            attach_file_drop(drawer_page.root());
            attach_file_drop(cal_page.root());
            attach_file_drop(plugins_page.root());
            attach_file_drop(&drop_box);
        }

        {
            let key = gtk4::EventControllerKey::new();
            let buttons = dock_buttons.clone();
            let clips = clip_page.clone();
            key.connect_key_pressed(move |_k, keyval, _code, modifiers| {
                if keyval == gdk::Key::Escape {
                    crate::app::request_collapse_all();
                    gtk4::glib::Propagation::Stop
                } else if modifiers.contains(gdk::ModifierType::CONTROL_MASK) {
                    if keyval == gdk::Key::f || keyval == gdk::Key::F {
                        if let Some((_, button)) =
                            buttons.iter().find(|(tab, _)| *tab == Tab::Clipboard)
                        {
                            button.set_active(true);
                            clips.focus_search();
                            return gtk4::glib::Propagation::Stop;
                        }
                    }
                    let index = shortcut_tab_index(keyval);
                    if let Some((_, button)) =
                        index.and_then(|i| buttons.iter().filter(|(_, b)| b.is_visible()).nth(i))
                    {
                        button.set_active(true);
                        button.grab_focus();
                        gtk4::glib::Propagation::Stop
                    } else {
                        gtk4::glib::Propagation::Proceed
                    }
                } else {
                    gtk4::glib::Propagation::Proceed
                }
            });
            win.add_controller(key);
        }

        let pointer_flag = Rc::new(Cell::new(false));
        {
            let motion = gtk4::EventControllerMotion::new();
            motion.connect_enter(move |_m, _x, _y| {
                crate::app::surface_pointer_enter();
            });
            motion.connect_leave(move |_m| {
                crate::app::surface_pointer_leave();
            });
            win.add_controller(motion);
        }

        let p = Self {
            win,
            stack,
            dock,
            dock_wrap: dock_wrap.clone(),
            content,
            bg,
            dock_buttons,
            pointer_flag,
            collapse_src: Rc::new(Cell::new(None)),
            progress,
            vel,
            target,
            tick,
            home_page,
            shelf_page,
            clip_page,
            drawer_page,
            cal_page,
            plugins_page,
            drop_revealer,
        };
        p.shelf_page.reload();
        p.clip_page.reload(None);
        p.cal_page.rebuild();
        p.media_update();
        p.plugins_reload();
        // GTK 4.22's Wayland session cleanup assumes every application window
        // has a native surface, including a hidden panel removed on hotplug.
        // Realize while its monitor is valid; this does not map or show it.
        gtk4::prelude::WidgetExt::realize(&p.win);
        p
    }

    pub fn expand(&self) {
        super::with_shared(|sh| {
            sh.expanded.set(true);
            if !self.win.is_visible() {
                self.win.present();
            }
            self.win.set_visible(true);
            self.show_tab(sh.tab.get());
            self.cancel_collapse_timer();
            self.target.set(1.0);
            self.start_anim();
        });
        crate::app::show_pills(false);
    }

    pub fn collapse(&self) {
        self.target.set(0.0);
        self.start_anim();
    }

    pub fn collapse_now(&self) {
        self.cancel_collapse_timer();
        if let Some(tick) = self.tick.take() {
            tick.remove();
        }
        self.target.set(0.0);
        self.progress.set(0.0);
        self.vel.set(0.0);
        self.content.set_opacity(0.0);
        self.dock.set_opacity(0.0);
        self.dock_wrap.set_opacity(0.0);
        liquid::clear_input_region(&self.win);
        self.win.set_visible(false);
    }

    pub fn poke_collapse_timer(&self) {
        self.cancel_collapse_timer();
    }

    pub fn note_pointer(&self, on: bool) {
        self.pointer_flag.set(on);
        if on {
            self.cancel_collapse_timer();
        }
    }

    pub fn set_drop_veil(&self, on: bool) {
        self.drop_revealer.set_reveal_child(on);
        self.drop_revealer.set_can_target(on);
    }

    pub fn schedule_collapse_if_unhovered(&self) {
        super::with_shared(|sh| {
            if !sh.expanded.get() || sh.pinned.get() || self.pointer_flag.get() {
                return;
            }
            let ms = sh.cfg.borrow().behavior.collapse_on_leave_ms;
            self.cancel_collapse_timer();
            let pin = self.pointer_flag.clone();
            let src_slot = self.collapse_src.clone();
            let src =
                glib::timeout_add_local_once(std::time::Duration::from_millis(ms), move || {
                    src_slot.set(None);
                    if !pin.get() {
                        crate::app::request_collapse_all();
                    }
                });
            self.collapse_src.set(Some(src));
        });
    }

    fn cancel_collapse_timer(&self) {
        if let Some(src) = self.collapse_src.take() {
            src.remove();
        }
    }

    fn start_anim(&self) {
        let progress = self.progress.clone();
        let vel = self.vel.clone();
        let target = self.target.clone();
        let bg = self.bg.clone();
        let bg_tick = bg.clone();
        let content = self.content.clone();
        let dock = self.dock.clone();
        let dock_wrap = self.dock_wrap.clone();
        let win = self.win.clone();
        let tick = self.tick.clone();
        let frame = Rc::new(Cell::new(0u32));
        motion::drive(&tick, &bg_tick, move |dt| {
            let tgt = target.get();
            let spring = if tgt > 0.5 {
                Spring::OPEN
            } else {
                Spring::CLOSE
            };
            let (p, v) = spring.step(progress.get(), vel.get(), tgt, dt);
            progress.set(p);
            vel.set(v);
            bg.queue_draw();
            content.set_opacity(motion::content_opacity(p));
            let d_op = motion::dock_opacity(p);
            dock.set_opacity(d_op);
            dock_wrap.set_opacity(d_op);

            // throttle input region updates to ~20Hz to avoid per-frame layout + Wayland round-trip
            let f = frame.get() + 1;
            frame.set(if f == 3 { 0 } else { f });
            let should_update_region = f == 3 || spring.settled(p, v, tgt);
            if should_update_region {
                let ww = win.width().max(1) as f64;
                let wh = win.height().max(1) as f64;
                let cap = liquid::geom(ww, wh, p, DOCK_RESERVE);
                let dock_hit = if d_op > 0.05 {
                    // include settings gear which lives in dock_wrap, not dock
                    liquid::widget_rect_in(&win, &dock_wrap)
                } else {
                    None
                };
                liquid::apply_input_region(&win, cap, dock_hit);
            }

            if spring.settled(p, v, tgt) {
                progress.set(tgt);
                vel.set(0.0);
                content.set_opacity(motion::content_opacity(tgt));
                dock.set_opacity(motion::dock_opacity(tgt));
                dock_wrap.set_opacity(motion::dock_opacity(tgt));
                bg.queue_draw();
                if tgt < 0.5 {
                    liquid::clear_input_region(&win);
                    win.set_visible(false);
                    super::with_shared(|sh| sh.expanded.set(false));
                    crate::app::show_pills(true);
                } else {
                    let ww = win.width().max(1) as f64;
                    let wh = win.height().max(1) as f64;
                    let cap = liquid::geom(ww, wh, 1.0, DOCK_RESERVE);
                    liquid::apply_input_region(&win, cap, liquid::widget_rect_in(&win, &dock_wrap));
                }
                return false;
            }
            true
        });
    }

    pub fn show_tab(&self, t: Tab) {
        let previous = self.stack.visible_child_name();
        let t = if self.dock_buttons.iter().any(|(tab, _)| *tab == t) {
            t
        } else {
            Tab::Home
        };
        self.sync_plugin_dock_visibility(t);
        for (tab, b) in &self.dock_buttons {
            b.set_active(*tab == t);
        }
        self.stack.set_visible_child_name(tab_name(t));
        match t {
            Tab::Home => self.home_page.tick(),
            Tab::Calendar => self.cal_page.tick(),
            Tab::Clipboard if previous.as_deref() == Some("clip") => self.clip_page.reload(None),
            Tab::Plugins => {
                super::with_shared(|sh| self.plugins_page.reload(sh));
            }
            _ => {}
        }
    }

    pub fn media_update(&self) {
        self.home_page.refresh();
    }
    pub fn shelf_reload(&self) {
        self.shelf_page.reload();
    }
    pub fn clip_reload(&self) {
        self.clip_page.reload(None);
    }
    pub fn cal_reload(&self) {
        self.cal_page.rebuild();
        self.poke_collapse_timer();
    }
    pub fn notices_reload(&self, shared: &Rc<Shared>) {
        self.home_page.notices_reload(shared);
    }
    pub fn home_reload(&self) {
        self.home_page.apply_store();
        self.drawer_page.rebuild();
    }
    pub fn plugins_reload(&self) {
        super::with_shared(|sh| {
            self.home_page.plugins_reload(sh);
            self.plugins_page.reload(sh);
            self.sync_plugin_dock_visibility(sh.tab.get());
        });
    }

    fn sync_plugin_dock_visibility(&self, active_tab: Tab) {
        let Some((_, btn)) = self
            .dock_buttons
            .iter()
            .find(|(tab, _)| *tab == Tab::Plugins)
        else {
            return;
        };
        let want = super::with_shared(|sh| {
            sh.cfg.borrow().features.plugins
                && (sh.plugins.borrow().activity_count() > 0 || active_tab == Tab::Plugins)
        })
        .unwrap_or(false);
        if btn.is_visible() != want {
            btn.set_visible(want);
            if self.win.is_visible() && self.target.get() > 0.5 {
                let win_weak = self.win.downgrade();
                let dock_wrap_weak = self.dock_wrap.downgrade();
                schedule_input_region_refresh(
                    &win_weak,
                    &dock_wrap_weak,
                    &self.target,
                    &self.progress,
                );
            }
        }
    }

    pub fn tick(&self) {
        if !self.win.is_visible() {
            return;
        }
        match self.stack.visible_child_name().as_deref() {
            Some("home") => self.home_page.tick(),
            Some("cal") => self.cal_page.tick(),
            Some("plugins") => {
                super::with_shared(|sh| self.plugins_page.tick(sh));
            }
            _ => {}
        }
    }
}

fn schedule_input_region_refresh(
    win_weak: &glib::WeakRef<ApplicationWindow>,
    dock_wrap_weak: &glib::WeakRef<gtk4::Box>,
    target: &Rc<Cell<f64>>,
    progress: &Rc<Cell<f64>>,
) {
    let win_weak = win_weak.clone();
    let dock_wrap_weak = dock_wrap_weak.clone();
    let target = target.clone();
    let progress = progress.clone();
    glib::idle_add_local_once(move || {
        let (Some(win), Some(dock_wrap)) = (win_weak.upgrade(), dock_wrap_weak.upgrade()) else {
            return;
        };
        if !win.is_visible() || target.get() <= 0.5 {
            return;
        }
        let ww = win.width().max(1) as f64;
        let wh = win.height().max(1) as f64;
        let p = progress.get();
        let cap = liquid::geom(ww, wh, p, DOCK_RESERVE);
        let dock_hit = if motion::dock_opacity(p) > 0.05 {
            liquid::widget_rect_in(&win, &dock_wrap)
        } else {
            None
        };
        liquid::apply_input_region(&win, cap, dock_hit);
    });
}

fn shortcut_tab_index(keyval: gdk::Key) -> Option<usize> {
    match keyval {
        gdk::Key::_1 => Some(0),
        gdk::Key::_2 => Some(1),
        gdk::Key::_3 => Some(2),
        gdk::Key::_4 => Some(3),
        gdk::Key::_5 => Some(4),
        gdk::Key::_6 => Some(5),
        _ => None,
    }
}

impl Drop for PanelUi {
    fn drop(&mut self) {
        self.cancel_collapse_timer();
        if let Some(tick) = self.tick.take() {
            tick.remove();
        }
        self.win.destroy();
    }
}

fn tab_name(t: Tab) -> &'static str {
    match t {
        Tab::Home => "home",
        Tab::Inbox => "inbox",
        Tab::Clipboard => "clip",
        Tab::Widgets => "widgets",
        Tab::Calendar => "cal",
        Tab::Plugins => "plugins",
    }
}

fn file_drop_formats() -> gdk::ContentFormats {
    gdk::ContentFormats::builder()
        .add_type(gdk::FileList::static_type())
        .add_type(gdk::Texture::static_type())
        .add_type(String::static_type())
        .add_mime_type("text/uri-list")
        .add_mime_type("text/plain;charset=utf-8")
        .add_mime_type("text/plain")
        .add_mime_type("image/png")
        .add_mime_type("image/jpeg")
        .add_mime_type("image/webp")
        .build()
}

/// File drops on the notch or any tab land in the Inbox.
pub(crate) fn attach_file_drop(widget: &impl gtk4::prelude::IsA<gtk4::Widget>) {
    let dt = DropTarget::builder()
        .formats(&file_drop_formats())
        .actions(gdk::DragAction::COPY)
        .build();
    dt.connect_enter(move |_dt, _x, _y| {
        crate::app::drop_hover(true);
        gdk::DragAction::COPY
    });
    dt.connect_motion(move |_dt, _x, _y| gdk::DragAction::COPY);
    dt.connect_leave(move |_dt| {
        crate::app::drop_hover(false);
    });
    dt.connect_drop(move |_dt, value, _x, _y| {
        crate::app::drop_commit(value);
        true
    });
    widget.add_controller(dt);
}

/// Interpret a dropped GDK Value and store it on the shelf.
pub(crate) fn handle_dropped_value(shared: &Rc<Shared>, value: &glib::Value) {
    let mut files = Vec::new();
    let mut texts = Vec::new();
    if let Ok(list) = value.get::<gdk::FileList>() {
        for file in list.files() {
            if let Some(path) = file.path() {
                files.push(path.to_string_lossy().into_owned());
            } else if !file.uri().is_empty() {
                texts.push(file.uri().to_string());
            }
        }
    } else if let Ok(texture) = value.get::<gdk::Texture>() {
        // Encode in memory: no temporary-file race or redundant disk roundtrip.
        shared
            .shelf
            .borrow_mut()
            .add_image(texture.save_to_png_bytes().to_vec());
    } else if let Ok(text) = value
        .get::<String>()
        .or_else(|_| value.get::<glib::GString>().map(|s| s.to_string()))
    {
        for item in parse_payload(&text) {
            match item {
                PayloadKind::File(path) => files.push(path),
                PayloadKind::Text(text) => texts.push(text),
            }
        }
    }
    {
        let mut shelf = shared.shelf.borrow_mut();
        shelf.add_files(&files);
        shelf.add_texts(&texts);
    }
    crate::app::refresh_after_shelf_change();
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PayloadKind {
    File(String),
    Text(String),
}

pub(crate) fn parse_payload(text: &str) -> Vec<PayloadKind> {
    let lines: Vec<_> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return Vec::new();
    }
    // A URI list can have comment lines. Ordinary multiline text is one clip,
    // preserving its original whitespace and line breaks.
    let has_target = lines.iter().any(|line| !line.starts_with('#'));
    let uri_list = has_target
        && lines.iter().all(|line| {
            line.starts_with('#')
                || line.starts_with("file://")
                || line.starts_with('/')
                || looks_like_url(line)
        });
    if !uri_list {
        return vec![PayloadKind::Text(text.to_string())];
    }
    lines
        .into_iter()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            if line.starts_with("file://") {
                gtk4::gio::File::for_uri(line)
                    .path()
                    .map(|path| PayloadKind::File(path.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| PayloadKind::Text(line.to_string()))
            } else if line.starts_with('/') {
                PayloadKind::File(line.to_string())
            } else {
                PayloadKind::Text(line.to_string())
            }
        })
        .collect()
}

fn looks_like_url(s: &str) -> bool {
    s.starts_with("http://")
        || s.starts_with("https://")
        || s.starts_with("ftp://")
        || s.starts_with("mailto:")
}

#[cfg(test)]
mod payload_tests {
    use super::{parse_payload, PayloadKind};

    #[test]
    fn multiline_text_keeps_its_structure() {
        let text = "First line\n  indented second line\n";
        assert_eq!(parse_payload(text), vec![PayloadKind::Text(text.into())]);
    }

    #[test]
    fn uri_lists_decode_paths_and_ignore_comments() {
        assert_eq!(
            parse_payload("# Files\r\nfile:///tmp/one%20two.txt\r\nfile://localhost/tmp/three.txt"),
            vec![
                PayloadKind::File("/tmp/one two.txt".into()),
                PayloadKind::File("/tmp/three.txt".into()),
            ]
        );
    }

    #[test]
    fn mixed_prose_and_urls_stays_one_text_item() {
        let text = "Read this:\nhttps://example.com";
        assert_eq!(parse_payload(text), vec![PayloadKind::Text(text.into())]);
    }

    #[test]
    fn shortcut_tab_index_covers_ctrl_1_through_6() {
        use gtk4::gdk::Key;
        assert_eq!(super::shortcut_tab_index(Key::_1), Some(0));
        assert_eq!(super::shortcut_tab_index(Key::_5), Some(4));
        assert_eq!(super::shortcut_tab_index(Key::_6), Some(5));
        assert_eq!(super::shortcut_tab_index(Key::_7), None);
    }
}
