//! Home shelf: renders whichever widgets are enabled in the widget store
//! (Timer, Media, Clock). Widgets are dragged in from the drawer via
//! the `text/x-naarchy-widget` mime type.

use super::media::MediaPage;
use super::timer::TimerUi;
use super::{label, vbox, Shared};
use crate::widget_store::WidgetKind;
use gtk4::prelude::*;
use gtk4::{gdk, glib, DropTarget, Label};
use std::cell::RefCell;
use std::rc::Rc;

pub const WIDGET_MIME: &str = "text/x-naarchy-widget";

struct Slot {
    kind: WidgetKind,
    box_: gtk4::Box,
    clock_lbl: Option<Label>,
    clock_date: Option<Label>,
    media: Option<MediaPage>,
    timer: Option<TimerUi>,
}

pub struct HomePage {
    root: gtk4::Box,
    notices: super::notices::ListSection,
    grid: gtk4::Grid,
    plugin_widgets: super::plugins_view::HomeWidgetsSection,
    slots: Vec<Slot>,
    empty: gtk4::Box,
    active: RefCell<Vec<WidgetKind>>,
}

/// Pure visibility rule for the Home empty-state placeholder: show it ONLY when
/// both built-in Home widgets and plugin `home-widget` cards are empty.
pub(crate) fn home_empty_visible(builtin_empty: bool, plugin_widgets_empty: bool) -> bool {
    builtin_empty && plugin_widgets_empty
}

impl HomePage {
    pub fn build(shared: &Rc<Shared>) -> Self {
        let root = vbox(12);
        root.set_css_classes(&["na-panel-pad"]);
        let head = super::hbox(12);
        let heading = super::page_heading(
            "Make room for your day",
            "Your essentials, a little closer.",
        );
        heading.set_hexpand(true);
        head.append(&heading);
        let customize = gtk4::Button::with_label("Customize");
        customize.set_css_classes(&["na-btn", "ghost"]);
        customize.set_valign(gtk4::Align::Center);
        {
            let shared = shared.clone();
            customize.connect_clicked(move |_| {
                shared.tab.set(super::Tab::Widgets);
                shared.expand_now();
            });
        }
        head.append(&customize);
        root.append(&head);
        let notices = super::notices::ListSection::build(shared);
        root.append(notices.root());

        let grid = gtk4::Grid::new();
        grid.set_column_spacing(12);
        grid.set_row_spacing(12);
        grid.set_column_homogeneous(true);
        grid.set_hexpand(true);
        grid.set_vexpand(true);
        root.append(&grid);
        let plugin_widgets = super::plugins_view::HomeWidgetsSection::build(shared);
        root.append(plugin_widgets.root());
        let empty = super::empty_state(super::g::GRID, "A space that's yours", "Choose Customize to add a timer, your music or a clock. Keep the things you use close.");
        root.append(&empty);

        let mut slots = Vec::new();
        for kind in WidgetKind::all() {
            let slot_box = vbox(4);
            slot_box.set_css_classes(&["na-widget"]);
            slot_box.set_hexpand(true);
            slot_box.set_vexpand(true);

            let heading = label(
                &["na-widget-heading"],
                match kind {
                    WidgetKind::Timer => "FOCUS TIMER",
                    WidgetKind::Media => "NOW PLAYING",
                    WidgetKind::Clock => "LOCAL TIME",
                },
            );
            heading.set_xalign(0.0);
            slot_box.append(&heading);

            let body = vbox(4);
            body.set_hexpand(true);
            body.set_vexpand(true);
            body.set_valign(gtk4::Align::Center);
            slot_box.append(&body);

            let mut clock_lbl = None;
            let mut clock_date = None;
            let mut media = None;
            let mut timer = None;
            match kind {
                WidgetKind::Timer => timer = Some(TimerUi::build(shared)),
                WidgetKind::Media => media = Some(MediaPage::build(shared)),
                WidgetKind::Clock => {
                    let now = super::now_secs();
                    let fmt = shared.cfg.borrow().clock.format.clone();
                    clock_lbl = Some(label(&["na-clock-big"], &fmt_clock(now, &fmt)));
                    clock_date = Some(label(
                        &["na-dim"],
                        &crate::timefmt::strftime_local(now, "%A, %b %e"),
                    ));
                    body.append(clock_lbl.as_ref().unwrap());
                    body.append(clock_date.as_ref().unwrap());
                }
            }
            if let Some(t) = timer.as_ref() {
                body.append(t.root());
            }
            if let Some(m) = media.as_ref() {
                body.append(m.root());
            }
            slots.push(Slot {
                kind,
                box_: slot_box,
                clock_lbl,
                clock_date,
                media,
                timer,
            });
        }

        let formats = gdk::ContentFormats::builder()
            .add_mime_type(WIDGET_MIME)
            .build();
        let dt = DropTarget::builder()
            .formats(&formats)
            .actions(gdk::DragAction::COPY)
            .build();
        {
            let sh = shared.clone();
            dt.connect_drop(move |_dt, value, _x, _y| {
                let s = value.get::<String>().ok();
                if let Some(s) = s {
                    if let Some(kind) = WidgetKind::from_name(s.trim()) {
                        let added = sh.widgets.borrow_mut().add(kind);
                        if added {
                            crate::app::refresh_home();
                        }
                    }
                }
                true
            });
        }
        grid.add_controller(dt);

        let p = Self {
            root,
            notices,
            grid,
            plugin_widgets,
            slots,
            empty,
            active: RefCell::new(Vec::new()),
        };
        p.apply_store();
        p.notices.reload(shared);
        p.plugins_reload(shared);
        p
    }

    pub fn notices_reload(&self, shared: &Rc<Shared>) {
        self.notices.reload(shared);
    }

    pub fn plugins_reload(&self, shared: &Rc<Shared>) {
        self.plugin_widgets.reload(shared);
        self.sync_empty();
    }

    fn sync_empty(&self) {
        let builtin_empty = self.active.borrow().is_empty();
        let plugin_empty = !self.plugin_widgets.has_widgets();
        self.empty
            .set_visible(home_empty_visible(builtin_empty, plugin_empty));
    }

    /// Reorder + show children to match the current widget store.
    pub fn apply_store(&self) {
        let kinds: Vec<WidgetKind> = super::with_shared(|sh| {
            sh.widgets
                .borrow()
                .widgets
                .iter()
                .copied()
                .filter(|kind| match kind {
                    WidgetKind::Media => sh.cfg.borrow().features.media,
                    WidgetKind::Timer => sh.cfg.borrow().features.timer,
                    _ => true,
                })
                .collect()
        })
        .unwrap_or_default();
        self.grid.set_visible(!kinds.is_empty());
        if *self.active.borrow() == kinds {
            self.sync_empty();
            return;
        }
        *self.active.borrow_mut() = kinds.clone();
        self.sync_empty();
        while let Some(c) = self.grid.first_child() {
            self.grid.remove(&c);
        }
        let n = kinds.len();
        for (i, kind) in kinds.into_iter().enumerate() {
            if let Some(slot) = self.slots.iter().find(|s| s.kind == kind) {
                let col = if n == 1 { 0 } else { (i % 2) as i32 };
                let row = if n == 1 { 0 } else { (i / 2) as i32 };
                let span = if n == 1 || (n % 2 == 1 && i == n - 1) {
                    2
                } else {
                    1
                };
                self.grid.attach(&slot.box_, col, row, span, 1);
            }
        }
    }

    pub fn root(&self) -> &gtk4::Box {
        &self.root
    }

    pub fn tick(&self) {
        for s in &self.slots {
            if !self.in_store(s.kind) {
                continue;
            }
            if let Some(t) = s.timer.as_ref() {
                t.tick();
            }
            if let (Some(l), Some(d)) = (s.clock_lbl.as_ref(), s.clock_date.as_ref()) {
                let now = super::now_secs();
                let fmt = super::with_shared(|sh| sh.cfg.borrow().clock.format.clone())
                    .unwrap_or_else(|| "%H:%M".into());
                super::set_label_text(l, &fmt_clock(now, &fmt));
                super::set_label_text(d, &crate::timefmt::strftime_local(now, "%A, %b %e"));
            }
        }
    }

    pub fn refresh(&self) {
        for s in &self.slots {
            if let Some(m) = s.media.as_ref() {
                m.update();
            }
        }
    }

    fn in_store(&self, kind: WidgetKind) -> bool {
        super::with_shared(|sh| sh.widgets.borrow().has(kind)).unwrap_or(false)
    }
}

fn fmt_clock(now: u64, fmt: &str) -> String {
    crate::timefmt::strftime_local(now, if fmt.is_empty() { "%H:%M" } else { fmt })
}

pub fn drag_content(kind: WidgetKind) -> gdk::ContentProvider {
    let bytes = glib::Bytes::from(kind.name().as_bytes());
    gdk::ContentProvider::for_bytes(WIDGET_MIME, &bytes)
}

#[cfg(test)]
mod tests {
    use super::home_empty_visible;

    #[test]
    fn home_empty_state_shows_only_when_both_builtin_and_plugin_widgets_are_empty() {
        assert!(home_empty_visible(true, true));
        assert!(!home_empty_visible(true, false));
        assert!(!home_empty_visible(false, true));
        assert!(!home_empty_visible(false, false));
    }
}
