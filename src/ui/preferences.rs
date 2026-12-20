//! Native preferences write only edited keys so advanced configuration survives.

use super::{hbox, label, vbox};
use crate::plugins::loader::{PluginInventory, PluginRunState, PluginSummary};
use crate::plugins::manifest::{Permission, SandboxMode};
use crate::plugins::protocol::{sanitize_status_line, MAX_STATUS_LOG_CHARS};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{ApplicationWindow, Button, DropDown, SpinButton, Switch};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use toml::Value;

thread_local! {
    static WINDOW: RefCell<Option<ApplicationWindow>> = const { RefCell::new(None) };
    static PLUGINS_VIEW: RefCell<Option<Rc<PluginsSection>>> = const { RefCell::new(None) };
}

struct Preference {
    section: &'static str,
    key: &'static str,
    original: RefCell<Value>,
    read: Box<dyn Fn() -> Value>,
}

struct PluginRowWidgets {
    name: String,
    title_label: gtk4::Label,
    status_label: gtk4::Label,
    sandbox_label: gtk4::Label,
    desc_label: gtk4::Label,
    log_label: gtk4::Label,
    switch: Switch,
}

struct PluginsSection {
    win_weak: glib::WeakRef<ApplicationWindow>,
    status_weak: glib::WeakRef<gtk4::Label>,
    notice_label: gtk4::Label,
    empty_label: gtk4::Label,
    list_box: gtk4::Box,
    rows: RefCell<Vec<PluginRowWidgets>>,
    syncing: Cell<bool>,
    pending_toggles: RefCell<HashMap<String, (u64, bool)>>,
    pending_reload_seq: Cell<Option<u64>>,
    next_req_id: Cell<u64>,
}

impl PluginsSection {
    fn announce(&self, message: &str) {
        let clean = format_status_announcement(message);
        if let Some(status) = self.status_weak.upgrade() {
            status.set_text(&clean);
            status.announce(&clean, gtk4::AccessibleAnnouncementPriority::Medium);
        }
    }

    fn next_id(&self) -> u64 {
        let id = self.next_req_id.get().wrapping_add(1).max(1);
        self.next_req_id.set(id);
        id
    }

    fn apply_inventory(self: &Rc<Self>, inv_opt: Option<PluginInventory>) {
        let Some(win) = self.win_weak.upgrade() else {
            return;
        };
        let Some(inv) = inv_opt else {
            self.notice_label
                .set_text("Cannot inspect plugins directory (check XDG_CONFIG_HOME or HOME).");
            self.notice_label.set_visible(true);
            self.empty_label.set_text("");
            self.empty_label.set_visible(false);
            self.clear_rows();
            return;
        };

        if let Some(root_err) = &inv.root_error {
            let msg = format_status_announcement(&format!("Plugins directory error: {root_err}"));
            self.notice_label.set_text(&msg);
            self.notice_label.set_visible(true);
            self.empty_label.set_text("");
            self.empty_label.set_visible(false);
            self.clear_rows();
            return;
        }

        if let Some(notice) = plugin_inventory_notice(&inv) {
            self.notice_label.set_text(&notice);
            self.notice_label.set_visible(true);
        } else {
            self.notice_label.set_text("");
            self.notice_label.set_visible(false);
        }

        if inv.plugins.is_empty() {
            self.clear_rows();
            self.empty_label
                .set_text("No plugins installed in ~/.config/naarchy/plugins.");
            self.empty_label.set_visible(true);
            return;
        }

        self.empty_label.set_text("");
        self.empty_label.set_visible(false);

        let same_names = {
            let rows = self.rows.borrow();
            rows.len() == inv.plugins.len()
                && rows.iter().zip(&inv.plugins).all(|(r, p)| r.name == p.name)
        };

        if same_names {
            let pending = self.pending_toggles.borrow().clone();
            let rows = self.rows.borrow();
            self.syncing.set(true);
            for (row, summary) in rows.iter().zip(&inv.plugins) {
                let desired_override = pending.get(&summary.name).map(|&(_, want)| want);
                update_plugin_row(row, summary, inv.plugins_enabled, desired_override);
            }
            self.syncing.set(false);
            return;
        }

        // Preserve keyboard focus across list rebuilds if the user focused a plugin switch.
        let focused_plugin = GtkWindowExt::focus(&win).and_then(|w| {
            w.widget_name()
                .as_str()
                .strip_prefix("na-plugin-switch-")
                .map(str::to_string)
        });

        self.clear_rows();
        let pending = self.pending_toggles.borrow().clone();
        let mut new_rows = Vec::with_capacity(inv.plugins.len());
        self.syncing.set(true);
        for summary in &inv.plugins {
            let desired_override = pending.get(&summary.name).map(|&(_, want)| want);
            let (row_box, row_widgets) =
                build_plugin_row(self, summary, inv.plugins_enabled, desired_override);
            self.list_box.append(&row_box);
            new_rows.push(row_widgets);
        }
        self.syncing.set(false);
        if let Some(focus_name) = focused_plugin {
            if let Some(row) = new_rows.iter().find(|r| r.name == focus_name) {
                if row.switch.is_sensitive() {
                    row.switch.grab_focus();
                }
            }
        }
        *self.rows.borrow_mut() = new_rows;
    }

    fn clear_rows(&self) {
        self.rows.borrow_mut().clear();
        while let Some(child) = self.list_box.first_child() {
            self.list_box.remove(&child);
        }
    }

    fn on_toggle_result(&self, name: &str, enabled: bool, req_id: u64, result: Result<(), String>) {
        if self.win_weak.upgrade().is_none() {
            return;
        }
        let is_latest = {
            let mut pending = self.pending_toggles.borrow_mut();
            match pending.get(name) {
                Some(&(latest_id, _)) if latest_id == req_id => {
                    pending.remove(name);
                    true
                }
                Some(_) => false,
                None => true,
            }
        };
        if !is_latest {
            return;
        }
        match result {
            Ok(()) => {
                let verb = if enabled { "Enabled" } else { "Disabled" };
                self.announce(&format!("{verb} {name}."));
            }
            Err(error) => {
                self.syncing.set(true);
                if let Some(row) = self.rows.borrow().iter().find(|r| r.name == name) {
                    row.switch.set_active(!enabled);
                    row.switch.set_state(!enabled);
                }
                self.syncing.set(false);
                self.announce(&format!("Could not update {name}: {error}"));
            }
        }
    }

    fn on_reload_completed(&self, seq: u64) {
        if self.win_weak.upgrade().is_none() {
            return;
        }
        if self.pending_reload_seq.get() == Some(seq) {
            self.pending_reload_seq.set(None);
            self.announce("Plugins reloaded.");
        }
    }
}

/// Update the open Preferences window's Plugins section from a fresh inventory snapshot.
pub fn refresh_plugins(inventory: Option<PluginInventory>) {
    let view = PLUGINS_VIEW.with(|slot| slot.borrow().clone());
    if let Some(view) = view {
        view.apply_inventory(inventory);
    }
}

/// Deliver async per-plugin toggle completion feedback to the open Preferences window.
pub fn handle_toggle_result(name: &str, enabled: bool, req_id: u64, result: Result<(), String>) {
    let view = PLUGINS_VIEW.with(|slot| slot.borrow().clone());
    if let Some(view) = view {
        view.on_toggle_result(name, enabled, req_id, result);
    }
}

/// Announce completion of an explicit user-triggered Reload plugins click.
pub fn handle_reload_completed(seq: u64) {
    let view = PLUGINS_VIEW.with(|slot| slot.borrow().clone());
    if let Some(view) = view {
        view.on_reload_completed(seq);
    }
}

fn plugin_row_title(summary: &PluginSummary) -> String {
    match summary.version.as_deref() {
        Some(ver) if !ver.is_empty() => format!("{} v{}", summary.name, ver),
        _ => summary.name.clone(),
    }
}

fn plugin_status_css_class(state: PluginRunState) -> &'static str {
    match state {
        PluginRunState::Running => "na-plugin-running",
        PluginRunState::Disabled => "na-plugin-disabled",
        PluginRunState::Stopped => "na-plugin-stopped",
        PluginRunState::Blocked => "na-plugin-blocked",
        PluginRunState::Invalid => "na-plugin-invalid",
    }
}

fn plugin_sandbox_badge(summary: &PluginSummary) -> Option<&'static str> {
    if summary.state == PluginRunState::Invalid {
        return None;
    }
    match summary.sandbox? {
        SandboxMode::Strict if summary.permissions.contains(&Permission::Network) => {
            Some("Sandbox: strict (network)")
        }
        SandboxMode::Strict => Some("Sandbox: strict"),
        SandboxMode::None => Some("Unsandboxed"),
    }
}

fn plugin_inventory_notice(inv: &PluginInventory) -> Option<String> {
    let mut parts = Vec::new();
    if !inv.plugins_enabled {
        parts.push(
            "Global Plugins is turned off in Features above. Enable Plugins and click Save changes to run installed packages.".to_string(),
        );
        if inv.require_sandbox {
            parts.push(
                "Require plugin sandbox is enabled (only sandbox = \"strict\" plugins will run)."
                    .to_string(),
            );
        }
    } else {
        if inv.require_sandbox {
            parts.push(
                "Require plugin sandbox is enabled: only plugins with sandbox = \"strict\" will run."
                    .to_string(),
            );
        }
        let needs_sandbox = inv.require_sandbox
            || inv
                .plugins
                .iter()
                .any(|p| p.enabled && p.sandbox == Some(SandboxMode::Strict));
        if needs_sandbox && !inv.sandbox_available {
            let reason = inv
                .sandbox_error
                .as_deref()
                .map(|r| sanitize_status_line(r, MAX_STATUS_LOG_CHARS))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "bubblewrap (bwrap) unavailable".into());
            parts.push(format!(
                "Bubblewrap unavailable ({reason}): strict plugins will not start (install bubblewrap)."
            ));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

fn plugin_log_display(summary: &PluginSummary) -> Option<String> {
    let line = summary.last_log.as_deref().filter(|s| !s.is_empty())?;
    let clean = sanitize_status_line(line, MAX_STATUS_LOG_CHARS);
    if clean.is_empty() {
        return None;
    }
    Some(match summary.state {
        PluginRunState::Invalid => format!("Error: {clean}"),
        PluginRunState::Blocked => format!("Blocked: {clean}"),
        _ => format!("Last log: {clean}"),
    })
}

fn plugin_switch_description(summary: &PluginSummary, plugins_enabled: bool) -> String {
    let mut parts = vec![format!("Status: {}.", summary.state.label())];
    if let Some(sbx) = plugin_sandbox_badge(summary) {
        parts.push(format!("{sbx}."));
    }
    if !summary.description.is_empty() {
        parts.push(summary.description.clone());
    }
    match summary.state {
        PluginRunState::Invalid => {
            parts.push("Fix package errors before enabling.".into());
        }
        PluginRunState::Blocked => {
            parts.push("Blocked by sandbox policy. Package switch applies immediately.".into());
        }
        PluginRunState::Stopped if !plugins_enabled => {
            parts.push(
                "Global Plugins is off in Features. Package switch applies immediately.".into(),
            );
        }
        _ => {
            parts.push("Applies immediately.".into());
        }
    }
    if let Some(log_line) = plugin_log_display(summary) {
        parts.push(log_line);
    }
    parts.join(" ")
}

fn format_status_announcement(message: &str) -> String {
    let clean = sanitize_status_line(message, MAX_STATUS_LOG_CHARS);
    if clean.is_empty() {
        "Updated.".into()
    } else {
        clean
    }
}

fn build_plugin_row(
    section: &Rc<PluginsSection>,
    summary: &PluginSummary,
    plugins_enabled: bool,
    desired_override: Option<bool>,
) -> (gtk4::Box, PluginRowWidgets) {
    let card = hbox(14);
    card.set_css_classes(&["na-plugin-row"]);
    card.set_widget_name(&format!("na-plugin-row-{}", summary.name));

    let text_col = vbox(4);
    text_col.set_hexpand(true);

    let header = hbox(8);
    let title_label = label(&["na-preference-title"], "");
    title_label.set_xalign(0.0);
    title_label.set_hexpand(true);
    title_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    title_label.set_single_line_mode(true);

    let status_label = label(&["na-plugin-status"], "");
    status_label.set_valign(gtk4::Align::Center);
    status_label.set_halign(gtk4::Align::End);

    header.append(&title_label);
    header.append(&status_label);
    text_col.append(&header);

    // Compact left-aligned sandbox pill on its own row so 420px min-width never crushes titles.
    let sandbox_label = label(&["na-plugin-sandbox"], "");
    sandbox_label.set_halign(gtk4::Align::Start);
    sandbox_label.set_xalign(0.0);
    sandbox_label.set_visible(false);
    text_col.append(&sandbox_label);

    let desc_label = label(&["na-dim"], "");
    desc_label.set_xalign(0.0);
    desc_label.set_wrap(true);
    desc_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    text_col.append(&desc_label);

    let log_label = label(&["na-plugin-log"], "");
    log_label.set_xalign(0.0);
    log_label.set_wrap(true);
    log_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    text_col.append(&log_label);

    let switch = Switch::new();
    switch.set_valign(gtk4::Align::Center);
    switch.set_widget_name(&format!("na-plugin-switch-{}", summary.name));
    switch.update_relation(&[
        gtk4::accessible::Relation::LabelledBy(&[title_label.upcast_ref()]),
        gtk4::accessible::Relation::DescribedBy(&[
            status_label.upcast_ref(),
            sandbox_label.upcast_ref(),
            desc_label.upcast_ref(),
            log_label.upcast_ref(),
        ]),
    ]);

    let widgets = PluginRowWidgets {
        name: summary.name.clone(),
        title_label,
        status_label,
        sandbox_label,
        desc_label,
        log_label,
        switch: switch.clone(),
    };
    update_plugin_row(&widgets, summary, plugins_enabled, desired_override);

    {
        let section_weak = Rc::downgrade(section);
        let plugin_name = summary.name.clone();
        switch.connect_state_set(move |sw, desired| {
            let Some(sec) = section_weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if sec.syncing.get() {
                return glib::Propagation::Proceed;
            }
            let req_id = sec.next_id();
            sec.pending_toggles
                .borrow_mut()
                .insert(plugin_name.clone(), (req_id, desired));
            sw.set_state(desired);
            if let Err(err) =
                crate::app::set_plugin_package_enabled(plugin_name.clone(), desired, req_id)
            {
                sec.pending_toggles.borrow_mut().remove(&plugin_name);
                sec.syncing.set(true);
                sw.set_active(!desired);
                sw.set_state(!desired);
                sec.syncing.set(false);
                sec.announce(&err);
            }
            glib::Propagation::Stop
        });
    }

    card.append(&text_col);
    card.append(&switch);
    (card, widgets)
}

fn update_plugin_row(
    row: &PluginRowWidgets,
    summary: &PluginSummary,
    plugins_enabled: bool,
    desired_override: Option<bool>,
) {
    super::set_label_text(&row.title_label, &plugin_row_title(summary));
    super::set_label_text(&row.status_label, summary.state.label());
    row.status_label
        .set_css_classes(&["na-plugin-status", plugin_status_css_class(summary.state)]);

    if let Some(sbx) = plugin_sandbox_badge(summary) {
        super::set_label_text(&row.sandbox_label, sbx);
        row.sandbox_label.set_visible(true);
    } else {
        row.sandbox_label.set_text("");
        row.sandbox_label.set_visible(false);
    }

    if summary.description.is_empty() {
        row.desc_label.set_text("");
        row.desc_label.set_visible(false);
    } else {
        super::set_label_text(&row.desc_label, &summary.description);
        row.desc_label.set_visible(true);
    }

    if let Some(log_line) = plugin_log_display(summary) {
        super::set_label_text(&row.log_label, &log_line);
        row.log_label.set_visible(true);
    } else {
        row.log_label.set_text("");
        row.log_label.set_visible(false);
    }

    let can_toggle = summary.state != PluginRunState::Invalid;
    row.switch.set_sensitive(can_toggle);
    let active = desired_override.unwrap_or(summary.enabled);
    if row.switch.is_active() != active {
        row.switch.set_active(active);
    }
    if row.switch.state() != active {
        row.switch.set_state(active);
    }
    let a11y_desc = plugin_switch_description(summary, plugins_enabled);
    if row.switch.tooltip_text().as_deref() != Some(a11y_desc.as_str()) {
        row.switch.set_tooltip_text(Some(&a11y_desc));
        row.switch
            .update_property(&[gtk4::accessible::Property::Description(&a11y_desc)]);
    }
}

pub fn show(app: &gtk4::Application) {
    crate::app::request_collapse_all_now();
    if WINDOW.with(|window| {
        if let Some(window) = window.borrow().as_ref() {
            window.present();
            true
        } else {
            false
        }
    }) {
        crate::app::request_plugin_status_refresh();
        return;
    }
    let cfg = super::with_shared(|sh| sh.cfg.borrow().clone()).unwrap_or_default();
    let size = gtk4::gdk::Display::default()
        .and_then(|display| {
            app.active_window()
                .and_then(|w| w.surface())
                .and_then(|s| display.monitor_at_surface(&s))
                .or_else(|| {
                    display
                        .monitors()
                        .item(0)
                        .and_downcast::<gtk4::gdk::Monitor>()
                })
        })
        .map(|monitor| monitor.geometry());
    let width = size
        .as_ref()
        .map(|r| (r.width() - 80).clamp(420, 560))
        .unwrap_or(560);
    let height = size
        .as_ref()
        .map(|r| (r.height() - 80).clamp(360, 700))
        .unwrap_or(700);
    let win = ApplicationWindow::builder()
        .application(app)
        .title("Naarchy Preferences")
        .default_width(width)
        .default_height(height)
        .resizable(true)
        .build();
    win.set_size_request(420, 360);
    win.set_css_classes(&["naarchy", "na-preferences"]);
    {
        let key = gtk4::EventControllerKey::new();
        let win_weak = win.downgrade();
        key.connect_key_pressed(move |_, keyval, _, _| {
            if keyval == gtk4::gdk::Key::Escape {
                if let Some(window) = win_weak.upgrade() {
                    window.close();
                }
                gtk4::glib::Propagation::Stop
            } else {
                gtk4::glib::Propagation::Proceed
            }
        });
        win.add_controller(key);
    }
    let root = vbox(16);
    root.set_margin_top(24);
    root.set_margin_bottom(20);
    root.set_margin_start(24);
    root.set_margin_end(24);
    root.append(&super::page_heading(
        "Your island, your way",
        "Small details that make it feel like home.",
    ));

    let status = gtk4::Label::builder()
        .accessible_role(gtk4::AccessibleRole::Status)
        .label("")
        .build();
    status.set_css_classes(&["na-dim"]);
    status.set_wrap(true);
    status.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    status.set_hexpand(true);
    status.set_xalign(0.0);

    let scroll = gtk4::ScrolledWindow::new();
    scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    scroll.set_vexpand(true);
    scroll.add_css_class("na-scroll");
    let form = vbox(10);
    form.set_margin_end(8);
    scroll.set_child(Some(&form));
    root.append(&scroll);
    let mut preferences = Vec::new();

    section(&form, "Appearance");
    let theme = DropDown::from_strings(&["Follow desktop", "Dark", "Light"]);
    theme.set_selected(match cfg.appearance.theme.as_str() {
        "dark" => 1,
        "light" => 2,
        _ => 0,
    });
    row(
        &form,
        "Color scheme",
        "Use the desktop palette or choose a mode.",
        &theme,
    );
    preferences.push(Preference {
        section: "appearance",
        key: "theme",
        original: RefCell::new(Value::String(cfg.appearance.theme.clone())),
        read: Box::new(move || {
            Value::String(
                match theme.selected() {
                    1 => "dark",
                    2 => "light",
                    _ => "auto",
                }
                .into(),
            )
        }),
    });
    switch(
        &form,
        &mut preferences,
        "appearance",
        "omarchy",
        "Match desktop colors",
        "Use your current Omarchy accent and palette.",
        cfg.appearance.omarchy,
    );
    number(
        &form,
        &mut preferences,
        "appearance",
        "opacity",
        "Surface opacity",
        "Percent · lower values let the desktop show through.",
        cfg.appearance.opacity * 100.0,
        10.0,
        100.0,
        1.0,
        0.01,
    );
    switch(
        &form,
        &mut preferences,
        "appearance",
        "reduce_motion",
        "Reduce motion",
        "Show changes immediately without spring animations.",
        cfg.appearance.reduce_motion,
    );
    switch(
        &form,
        &mut preferences,
        "appearance",
        "halloween",
        "Halloween costumes",
        "Occasional fangs, cartoon drips, and a bat on October 31.",
        cfg.appearance.halloween,
    );
    switch(
        &form,
        &mut preferences,
        "clock",
        "show_in_pill",
        "Clock on the island",
        "Keep the current time visible while the island is closed.",
        cfg.clock.show_in_pill,
    );

    section(&form, "Interaction");
    switch(
        &form,
        &mut preferences,
        "behavior",
        "hover_open",
        "Open on hover",
        "Move your pointer to the island to reveal it.",
        cfg.behavior.hover_open,
    );
    number(
        &form,
        &mut preferences,
        "behavior",
        "hover_ms",
        "Hover delay",
        "Milliseconds before the top edge opens the island.",
        cfg.behavior.hover_ms as f64,
        50.0,
        2000.0,
        50.0,
        1.0,
    );
    number(
        &form,
        &mut preferences,
        "behavior",
        "collapse_on_leave_ms",
        "Close delay",
        "Milliseconds to keep the panel open after your pointer leaves.",
        cfg.behavior.collapse_on_leave_ms as f64,
        100.0,
        10000.0,
        50.0,
        1.0,
    );
    switch(
        &form,
        &mut preferences,
        "behavior",
        "hide_fullscreen",
        "Hide in fullscreen",
        "Let your movies, games and presentations take the stage.",
        cfg.behavior.hide_fullscreen,
    );

    section(&form, "Features");
    let restart = label(
        &["na-dim"],
        "Media, clipboard, calendar, and notification services require restarting Naarchy. Inbox, timer, and plugins apply immediately after saving.",
    );
    restart.set_wrap(true);
    restart.set_xalign(0.0);
    form.append(&restart);
    for (key, title, detail, active) in [
        (
            "shelf",
            "File inbox",
            "A temporary place for files, images and text. Applies immediately after saving.",
            cfg.features.shelf,
        ),
        (
            "timer",
            "Focus timer",
            "A countdown with presets and a finish chime. Applies immediately after saving.",
            cfg.features.timer,
        ),
        (
            "media",
            "Media controls",
            "Control music from compatible desktop apps. Requires restart.",
            cfg.features.media,
        ),
        (
            "clipboard",
            "Clipboard history",
            "Keep recent copies locally on this computer. Requires restart.",
            cfg.features.clipboard,
        ),
        (
            "calendar",
            "Calendar",
            "Your month and the events in your connected feeds. Requires restart.",
            cfg.features.calendar,
        ),
        (
            "notifications",
            "Notification banners",
            "Receive desktop notifications when no other notification service is active. Requires restart.",
            cfg.features.notifications,
        ),
        (
            "plugins",
            "Plugins",
            "Run installed plugin packages from ~/.config/naarchy/plugins. Applies immediately after saving.",
            cfg.features.plugins,
        ),
    ] {
        switch(
            &form,
            &mut preferences,
            "features",
            key,
            title,
            detail,
            active,
        );
    }
    switch(
        &form,
        &mut preferences,
        "plugins",
        "require_sandbox",
        "Require plugin sandbox",
        "Only run plugins with sandbox = \"strict\" using bubblewrap. Applies immediately after saving.",
        cfg.plugins.require_sandbox,
    );

    number(
        &form,
        &mut preferences,
        "clipboard",
        "max_entries",
        "Clipboard history size",
        "Recent items to keep, plus any pinned items.",
        cfg.clipboard.max_entries as f64,
        0.0,
        2000.0,
        10.0,
        1.0,
    );

    // Per-plugin status & live management section (Section 4.3 & Section 5).
    let plugins_head = hbox(10);
    plugins_head.set_margin_top(14);
    plugins_head.set_margin_bottom(2);
    let plugins_title = label(&["na-widget-heading"], "Plugins");
    plugins_title.set_xalign(0.0);
    plugins_title.set_hexpand(true);
    plugins_title.set_valign(gtk4::Align::Center);
    let reload_btn = Button::with_label("Reload plugins");
    reload_btn.set_widget_name("na-plugins-reload-btn");
    reload_btn.set_css_classes(&["na-btn", "ghost"]);
    reload_btn.set_valign(gtk4::Align::Center);
    reload_btn.set_tooltip_text(Some(
        "Rescan ~/.config/naarchy/plugins and restart changed or stopped plugins",
    ));
    reload_btn.update_property(&[gtk4::accessible::Property::Description(
        "Rescan installed plugin packages and reload them live without restarting Naarchy",
    )]);
    plugins_head.append(&plugins_title);
    plugins_head.append(&reload_btn);
    form.append(&plugins_head);

    let plugins_caption = label(
        &["na-dim"],
        "Per-plugin switches and Reload plugins apply immediately without clicking Save changes.",
    );
    plugins_caption.set_wrap(true);
    plugins_caption.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    plugins_caption.set_xalign(0.0);
    form.append(&plugins_caption);

    let notice_label = label(&["na-dim"], "");
    notice_label.set_wrap(true);
    notice_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    notice_label.set_xalign(0.0);
    notice_label.set_visible(false);
    form.append(&notice_label);

    let empty_label = label(&["na-dim"], "");
    empty_label.set_wrap(true);
    empty_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    empty_label.set_xalign(0.0);
    empty_label.set_visible(false);
    form.append(&empty_label);

    let list_box = vbox(8);
    list_box.set_widget_name("na-plugins-list");
    form.append(&list_box);

    let plugins_section = Rc::new(PluginsSection {
        win_weak: win.downgrade(),
        status_weak: status.downgrade(),
        notice_label,
        empty_label,
        list_box,
        rows: RefCell::new(Vec::new()),
        syncing: Cell::new(false),
        pending_toggles: RefCell::new(HashMap::new()),
        pending_reload_seq: Cell::new(None),
        next_req_id: Cell::new(0),
    });
    {
        let section_weak = Rc::downgrade(&plugins_section);
        reload_btn.connect_clicked(move |_| {
            let Some(sec) = section_weak.upgrade() else {
                return;
            };
            let seq = sec.next_id();
            match crate::app::reload_plugins_live(seq) {
                Ok(true) => {
                    sec.pending_reload_seq.set(Some(seq));
                    sec.announce("Reloading plugins…");
                }
                Ok(false) => {
                    sec.announce(
                        "Plugins are turned off in Features. Enable Plugins and save changes first.",
                    );
                }
                Err(error) => sec.announce(&error),
            }
        });
    }
    plugins_section.apply_inventory(crate::app::plugin_inventory());
    PLUGINS_VIEW.with(|slot| *slot.borrow_mut() = Some(plugins_section));
    crate::app::request_plugin_status_refresh();

    section(&form, "Calendar & privacy");
    let feeds_label = label(&["na-title"], "Calendar feed URLs");
    feeds_label.set_xalign(0.0);
    form.append(&feeds_label);
    let feeds_help = label(&["na-dim"], "One iCalendar feed URL per line. Leave empty to use the calendar without connected events. Feed changes take effect after restarting.");
    feeds_help.set_wrap(true);
    feeds_help.set_xalign(0.0);
    form.append(&feeds_help);
    let feeds = gtk4::TextView::new();
    feeds.add_css_class("na-entry");
    feeds.set_accepts_tab(false);
    feeds.set_wrap_mode(gtk4::WrapMode::Char);
    feeds.set_top_margin(8);
    feeds.set_bottom_margin(8);
    feeds.set_left_margin(8);
    feeds.set_right_margin(8);
    feeds.set_height_request(76);
    feeds.buffer().set_text(&cfg.calendar.feeds.join("\n"));
    feeds.set_tooltip_text(Some("Calendar feed URLs, one per line"));
    feeds.update_relation(&[
        gtk4::accessible::Relation::LabelledBy(&[feeds_label.upcast_ref()]),
        gtk4::accessible::Relation::DescribedBy(&[feeds_help.upcast_ref()]),
    ]);
    form.append(&feeds);
    preferences.push(Preference {
        section: "calendar",
        key: "feeds",
        original: RefCell::new(Value::Array(
            cfg.calendar
                .feeds
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        )),
        read: Box::new(move || {
            let buffer = feeds.buffer();
            Value::Array(
                buffer
                    .text(&buffer.start_iter(), &buffer.end_iter(), false)
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| Value::String(s.into()))
                    .collect(),
            )
        }),
    });
    switch(&form, &mut preferences, "calendar", "travel_times", "Travel estimates", "Optional: sends event addresses and your approximate location to geocoding and routing providers. Requires restart.", cfg.calendar.travel_times);
    let privacy = label(&["na-dim"], "Files and clipboard history stay on this computer. Removing a file from the inbox leaves the original file in place. Connected calendar feeds are fetched over the network.");
    privacy.set_xalign(0.0);
    privacy.set_wrap(true);
    form.append(&privacy);

    let footer = hbox(10);
    let advanced = Button::with_label("Open config");
    advanced.set_css_classes(&["na-btn", "ghost"]);
    advanced.set_tooltip_text(Some("Open configuration file in an editor"));
    advanced.update_property(&[gtk4::accessible::Property::Description(
        "Open configuration file in an editor",
    )]);
    {
        let status = status.clone();
        advanced.connect_clicked(move |_| {
            if let Err(error) = crate::util::open_config_in_editor() {
                let clean = format_status_announcement(&error);
                status.set_text(&clean);
                status.announce(&clean, gtk4::AccessibleAnnouncementPriority::Medium);
            }
        });
    }
    let save = Button::with_label("Save changes");
    save.set_css_classes(&["na-btn", "na-timer-start"]);
    save.set_valign(gtk4::Align::Center);
    footer.append(&advanced);
    footer.append(&status);
    footer.append(&save);
    let preferences = Rc::new(preferences);
    save.connect_clicked(move |_| {
        let announce_status = |message: &str| {
            let clean = format_status_announcement(message);
            status.set_text(&clean);
            status.announce(&clean, gtk4::AccessibleAnnouncementPriority::Medium);
        };
        let edits: Vec<_> = preferences
            .iter()
            .filter_map(|p| {
                let value = (p.read)();
                (value != *p.original.borrow()).then_some((p.section, p.key, value))
            })
            .collect();
        if edits.is_empty() {
            announce_status("All up to date");
            return;
        }
        match crate::config::Config::save_patch(&edits) {
            Ok(()) => {
                let restart = needs_restart(&edits);
                for p in preferences.iter() {
                    *p.original.borrow_mut() = (p.read)();
                }
                announce_status(if restart {
                    "Saved. Restart Naarchy for service changes."
                } else {
                    "Saved."
                });
            }
            Err(error) => announce_status(&format!("Could not save: {error}")),
        }
    });
    root.append(&footer);
    win.set_child(Some(&root));
    win.connect_close_request(|_| {
        WINDOW.with(|window| window.borrow_mut().take());
        PLUGINS_VIEW.with(|view| view.borrow_mut().take());
        gtk4::glib::Propagation::Proceed
    });
    win.connect_destroy(|_| {
        WINDOW.with(|window| window.borrow_mut().take());
        PLUGINS_VIEW.with(|view| view.borrow_mut().take());
    });
    WINDOW.with(|window| *window.borrow_mut() = Some(win.clone()));
    win.present();
}

fn section(form: &gtk4::Box, text: &str) {
    let title = label(&["na-widget-heading"], text);
    title.set_xalign(0.0);
    title.set_margin_top(14);
    title.set_margin_bottom(2);
    form.append(&title);
}

fn row(form: &gtk4::Box, title: &str, detail: &str, control: &impl IsA<gtk4::Widget>) {
    let row = hbox(18);
    row.set_margin_top(5);
    row.set_margin_bottom(5);
    let text = vbox(3);
    text.set_hexpand(true);
    let title_label = label(&["na-preference-title"], title);
    title_label.set_xalign(0.0);
    let detail_label = label(&["na-dim"], detail);
    detail_label.set_wrap(true);
    detail_label.set_max_width_chars(38);
    detail_label.set_xalign(0.0);
    text.append(&title_label);
    text.append(&detail_label);
    control.set_valign(gtk4::Align::Center);
    control.set_tooltip_text(Some(title));
    control.as_ref().update_relation(&[
        gtk4::accessible::Relation::LabelledBy(&[title_label.upcast_ref()]),
        gtk4::accessible::Relation::DescribedBy(&[detail_label.upcast_ref()]),
    ]);
    row.append(&text);
    row.append(control);
    form.append(&row);
}

#[allow(clippy::too_many_arguments)]
fn switch(
    form: &gtk4::Box,
    values: &mut Vec<Preference>,
    section: &'static str,
    key: &'static str,
    title: &str,
    detail: &str,
    active: bool,
) {
    let control = Switch::new();
    control.set_active(active);
    row(form, title, detail, &control);
    values.push(Preference {
        section,
        key,
        original: RefCell::new(Value::Boolean(active)),
        read: Box::new(move || Value::Boolean(control.is_active())),
    });
}

#[allow(clippy::too_many_arguments)]
fn number(
    form: &gtk4::Box,
    values: &mut Vec<Preference>,
    section: &'static str,
    key: &'static str,
    title: &str,
    detail: &str,
    value: f64,
    min: f64,
    max: f64,
    step: f64,
    factor: f64,
) {
    // Preserve advanced values when the UI's suggested range changes between
    // releases; opening preferences must never turn an untouched key into an edit.
    let control = SpinButton::with_range(min.min(value), max.max(value), step);
    control.set_value(value);
    control.set_digits(0);
    control.set_width_chars(4);
    row(form, title, detail, &control);
    let as_value = move |value: f64| {
        if factor == 1.0 {
            Value::Integer(value.round() as i64)
        } else {
            Value::Float((value * factor * 100.0).round() / 100.0)
        }
    };
    values.push(Preference {
        section,
        key,
        original: RefCell::new(as_value(value)),
        read: Box::new(move || {
            control.update();
            as_value(control.value())
        }),
    });
}

fn needs_restart(edits: &[(&str, &str, Value)]) -> bool {
    edits.iter().any(|(section, key, _)| {
        *section == "calendar"
            || (*section == "features" && !matches!(*key, "shelf" | "timer" | "plugins"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugins_toggle_applies_live_without_restart_notice() {
        assert!(!needs_restart(&[(
            "features",
            "plugins",
            Value::Boolean(false)
        )]));
        assert!(!needs_restart(&[(
            "plugins",
            "require_sandbox",
            Value::Boolean(true)
        )]));
        assert!(!needs_restart(&[(
            "features",
            "shelf",
            Value::Boolean(true)
        )]));
        assert!(!needs_restart(&[(
            "features",
            "timer",
            Value::Boolean(true)
        )]));
        assert!(needs_restart(&[(
            "features",
            "media",
            Value::Boolean(false)
        )]));
        assert!(needs_restart(&[(
            "features",
            "notifications",
            Value::Boolean(true)
        )]));
        assert!(needs_restart(&[(
            "calendar",
            "travel_times",
            Value::Boolean(true)
        )]));
    }

    #[test]
    fn plugin_row_formatting_and_accessible_descriptions_cover_all_states_and_sanitize() {
        use crate::plugins::manifest::Slot;
        let running = PluginSummary {
            name: "t3-live".into(),
            version: Some("0.2.0".into()),
            description: "Active T3 Code runs".into(),
            api: Some(2),
            slot: Some(Slot::LiveActivity),
            sandbox: Some(SandboxMode::None),
            permissions: Vec::new(),
            enabled: true,
            state: PluginRunState::Running,
            last_log: Some("\x1b[31mconnected\x1b[0m\nline2".into()),
        };
        assert_eq!(plugin_row_title(&running), "t3-live v0.2.0");
        assert_eq!(plugin_status_css_class(running.state), "na-plugin-running");
        assert_eq!(plugin_sandbox_badge(&running), Some("Unsandboxed"));
        assert_eq!(
            plugin_log_display(&running).as_deref(),
            Some("Last log: connected line2")
        );
        let desc = plugin_switch_description(&running, true);
        assert!(desc.contains("Status: Running."));
        assert!(desc.contains("Unsandboxed."));
        assert!(desc.contains("Applies immediately."));
        assert!(!desc.contains('\x1b') && !desc.contains('\n'));

        let blocked = PluginSummary {
            name: "net-plugin".into(),
            version: Some("1.0.0".into()),
            description: "Strict plugin".into(),
            api: Some(2),
            slot: Some(Slot::HomeWidget),
            sandbox: Some(SandboxMode::Strict),
            permissions: vec![Permission::Network],
            enabled: true,
            state: PluginRunState::Blocked,
            last_log: Some("bubblewrap (bwrap) not found".into()),
        };
        assert_eq!(plugin_status_css_class(blocked.state), "na-plugin-blocked");
        assert_eq!(
            plugin_sandbox_badge(&blocked),
            Some("Sandbox: strict (network)")
        );
        assert_eq!(
            plugin_log_display(&blocked).as_deref(),
            Some("Blocked: bubblewrap (bwrap) not found")
        );
        let blk_desc = plugin_switch_description(&blocked, true);
        assert!(blk_desc.contains("Status: Sandbox blocked."));
        assert!(blk_desc.contains("Sandbox: strict (network)."));
        assert!(blk_desc.contains("Blocked by sandbox policy."));

        let disabled = PluginSummary {
            name: "paused".into(),
            version: Some("1.0".into()),
            description: String::new(),
            api: Some(1),
            slot: Some(Slot::LiveActivity),
            sandbox: Some(SandboxMode::Strict),
            permissions: Vec::new(),
            enabled: false,
            state: PluginRunState::Disabled,
            last_log: None,
        };
        assert_eq!(
            plugin_status_css_class(disabled.state),
            "na-plugin-disabled"
        );
        assert_eq!(plugin_sandbox_badge(&disabled), Some("Sandbox: strict"));
        assert_eq!(plugin_log_display(&disabled), None);
        assert!(plugin_switch_description(&disabled, true).contains("Status: Disabled."));

        let stopped_global_off = PluginSummary {
            name: "alpha".into(),
            version: Some("1.0".into()),
            description: "Demo".into(),
            api: Some(2),
            slot: Some(Slot::LiveActivity),
            sandbox: Some(SandboxMode::None),
            permissions: Vec::new(),
            enabled: true,
            state: PluginRunState::Stopped,
            last_log: None,
        };
        assert_eq!(
            plugin_status_css_class(stopped_global_off.state),
            "na-plugin-stopped"
        );
        let off_desc = plugin_switch_description(&stopped_global_off, false);
        assert!(off_desc.contains("Status: Stopped."));
        assert!(off_desc.contains("Global Plugins is off"));

        let invalid = PluginSummary {
            name: "broken".into(),
            version: None,
            description: String::new(),
            api: None,
            slot: None,
            sandbox: None,
            permissions: Vec::new(),
            enabled: true,
            state: PluginRunState::Invalid,
            last_log: Some("invalid plugin.toml".into()),
        };
        assert_eq!(plugin_row_title(&invalid), "broken");
        assert_eq!(plugin_status_css_class(invalid.state), "na-plugin-invalid");
        assert_eq!(plugin_sandbox_badge(&invalid), None);
        assert_eq!(
            plugin_log_display(&invalid).as_deref(),
            Some("Error: invalid plugin.toml")
        );
        let inv_desc = plugin_switch_description(&invalid, true);
        assert!(inv_desc.contains("Status: Invalid."));
        assert!(inv_desc.contains("Fix package errors"));

        // Composed notice shows BOTH require_sandbox policy and bubblewrap unavailability.
        let inv_both = PluginInventory {
            plugins_enabled: true,
            require_sandbox: true,
            sandbox_available: false,
            sandbox_error: Some("bubblewrap (bwrap) not found".into()),
            root_error: None,
            plugins: vec![blocked],
        };
        let notice = plugin_inventory_notice(&inv_both).unwrap();
        assert!(
            notice.contains("Require plugin sandbox is enabled"),
            "{notice}"
        );
        assert!(notice.contains("Bubblewrap unavailable"), "{notice}");

        // Footer announcements strip ANSI/control chars and stay bounded.
        let long_msg = format!("\x1b[31m{}\n\x07", "x".repeat(400));
        let clean = format_status_announcement(&long_msg);
        assert!(!clean.contains('\x1b') && !clean.contains('\n'));
        assert!(clean.chars().count() <= MAX_STATUS_LOG_CHARS);
    }
}
