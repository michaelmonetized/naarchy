//! Native GTK4 plugin surfaces (Section 4.2):
//! - [`HomeWidgetsSection`]: renders `slot = "home-widget"` cards on Home as
//!   compact key/value rows using strictly native GTK4 widgets (`use_markup = false`,
//!   zero raw Pango markup or plugin CSS).
//! - [`PluginsPage`]: multi-activity drawer view opened from the island's `+N`
//!   overflow button (or the Plugins tab), listing all active live activities
//!   across all running plugins in the exact same deterministic priority order
//!   as the island pill (`Board::sorted_activities`).

use super::{decorative_label, describe, g, hbox, plain_label, set_label_text, vbox, Shared};
use crate::plugins::loader::{PluginInventory, PluginRunState};
use crate::plugins::manifest::{Permission, SandboxMode};
use crate::plugins::protocol::{self, Action, HomeWidgetRow};
use crate::plugins::{ActivityEntry, HomeWidgetEntry};
use gtk4::prelude::*;
use gtk4::{Application, Button, Grid, Label};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// Plain-text sandbox badge label for a plugin package (never relies on color alone).
pub(crate) fn sandbox_badge_text(
    sandbox: Option<SandboxMode>,
    permissions: &[Permission],
) -> Option<&'static str> {
    match sandbox? {
        SandboxMode::Strict if permissions.contains(&Permission::Network) => {
            Some("Sandbox: strict (network)")
        }
        SandboxMode::Strict => Some("Sandbox: strict"),
        SandboxMode::None => Some("Unsandboxed"),
    }
}

/// Build a `plugin_name -> sandbox_badge` map from a cached [`PluginInventory`].
pub(crate) fn sandbox_map_from_inventory(inv: &PluginInventory) -> HashMap<String, String> {
    inv.plugins
        .iter()
        .filter(|p| p.state != PluginRunState::Invalid)
        .filter_map(|p| {
            let badge = sandbox_badge_text(p.sandbox, &p.permissions)?;
            Some((p.name.clone(), badge.to_string()))
        })
        .collect()
}

/// Short plain-text action cue displayed on clickable API 2 rows.
pub(crate) fn action_cue_label(action: &Action) -> &'static str {
    match action {
        Action::Url(_) => "Open link",
        Action::Invoke { .. } => "Run action",
    }
}

/// Transparent plain-text action description including destination host for URL actions.
pub(crate) fn action_target_detail(action: &Action) -> String {
    match action {
        Action::Url(url) => match protocol::url_display_host(url) {
            Some(host) => format!("Activate to open link ({host})."),
            None => "Activate to open link.".into(),
        },
        Action::Invoke { .. } => "Activate to run plugin action.".into(),
    }
}

/// WCAG 2.4.4 plain-text accessible label for an actionable activity row
/// (includes row context + plugin attribution + destination host; excludes 1 Hz ticker).
pub(crate) fn activity_action_accessible_label(
    entry: &ActivityEntry,
    sandbox: Option<&str>,
    action: &Action,
) -> String {
    let mut parts = vec![entry.stable_label.clone()];
    if entry.urgent {
        parts.push("Urgent".into());
    }
    parts.push(format!("Plugin: {}", entry.plugin));
    if let Some(sbx) = sandbox {
        parts.push(sbx.to_string());
    }
    format!("{}. {}", parts.join(". "), action_target_detail(action))
}

/// WCAG 2.4.4 plain-text accessible label for an actionable Home widget key/value row.
pub(crate) fn home_widget_row_accessible_label(
    card_title: &str,
    plugin: &str,
    row: &HomeWidgetRow,
    action: &Action,
) -> String {
    format!(
        "{card_title} ({plugin}), {}: {}. {}",
        row.key,
        row.value,
        action_target_detail(action)
    )
}

/// Subtitle for the multi-activity drawer summarizing active items and plugin count.
pub(crate) fn activities_subtitle(entries: &[ActivityEntry]) -> String {
    if entries.is_empty() {
        return "Live updates from installed plugin packages.".into();
    }
    let mut plugins: Vec<&str> = entries.iter().map(|e| e.plugin.as_str()).collect();
    plugins.sort_unstable();
    plugins.dedup();
    match (entries.len(), plugins.len()) {
        (1, 1) => format!("1 active item from {}", plugins[0]),
        (n, 1) => format!("{n} active items from {}", plugins[0]),
        (n, p) => format!("{n} active items across {p} plugins"),
    }
}

type LiveActionSlot = Rc<RefCell<Option<(String, String, Action)>>>;

fn live_action_dispatch(slot: &LiveActionSlot) {
    let target = slot.borrow().clone();
    if let Some((plugin, id, action)) = target {
        crate::app::dispatch_plugin_action(plugin, id, action);
    }
}

fn focused_widget_in(root: &gtk4::Box) -> Option<gtk4::Widget> {
    let win = root.root().and_downcast::<gtk4::Window>()?;
    GtkWindowExt::focus(&win)
}

// ---------- Home widget cards (slot = "home-widget") ----------

struct KvRowWidgets {
    key_label: Label,
    value_label: Label,
    action_btn: Option<Button>,
    live_action: LiveActionSlot,
}

struct CardWidgets {
    plugin: String,
    has_icon: bool,
    icon_label: Option<Label>,
    title_label: Label,
    source_label: Label,
    rows: Vec<KvRowWidgets>,
}

/// Native GTK4 container on Home rendering active `slot = "home-widget"` cards.
/// Hidden completely (zero empty chrome) when no Home widget cards are active.
pub struct HomeWidgetsSection {
    root: gtk4::Box,
    grid: Grid,
    cards: RefCell<Vec<CardWidgets>>,
    has_cards: Cell<bool>,
}

impl HomeWidgetsSection {
    pub fn build(shared: &Rc<Shared>) -> Self {
        let root = vbox(8);
        root.set_css_classes(&["na-plugin-widgets"]);
        root.set_valign(gtk4::Align::Start);
        root.set_visible(false);

        let grid = Grid::new();
        grid.set_column_spacing(12);
        grid.set_row_spacing(12);
        grid.set_column_homogeneous(true);
        grid.set_hexpand(true);
        grid.set_valign(gtk4::Align::Start);
        root.append(&grid);

        let section = Self {
            root,
            grid,
            cards: RefCell::new(Vec::new()),
            has_cards: Cell::new(false),
        };
        section.reload(shared);
        section
    }

    pub fn root(&self) -> &gtk4::Box {
        &self.root
    }

    pub fn has_widgets(&self) -> bool {
        self.has_cards.get()
    }

    /// Synchronize Home widget cards from `Shared`. Clones snapshots and drops
    /// all `RefCell` borrows before touching GTK widgets; updates in-place when
    /// card/row structure is unchanged so periodic metric refreshes never drop focus.
    pub fn reload(&self, shared: &Rc<Shared>) {
        let (plugins_enabled, entries) = {
            let enabled = shared.cfg.borrow().features.plugins;
            let entries = if enabled {
                shared.plugins.borrow().sorted_widgets()
            } else {
                Vec::new()
            };
            (enabled, entries)
        };

        if !plugins_enabled || entries.is_empty() {
            let had_cards = self.has_cards.replace(false);
            if had_cards || !self.cards.borrow().is_empty() {
                self.clear_grid();
            }
            self.root.set_visible(false);
            return;
        }

        self.has_cards.set(true);
        self.root.set_visible(true);

        let same_shape = {
            let cards = self.cards.borrow();
            cards.len() == entries.len()
                && cards.iter().zip(&entries).all(|(card, entry)| {
                    card.plugin == entry.plugin
                        && card.has_icon == !entry.widget.icon.is_empty()
                        && card.rows.len() == entry.widget.rows.len()
                        && card
                            .rows
                            .iter()
                            .zip(&entry.widget.rows)
                            .all(|(rw, row)| rw.action_btn.is_some() == row.action.is_some())
                })
        };

        if same_shape {
            let cards = self.cards.borrow();
            for (card, entry) in cards.iter().zip(&entries) {
                update_card_in_place(card, entry);
            }
            return;
        }

        // Collision-free focus capture: match focused widget handle directly.
        let focused_key: Option<(String, usize)> =
            focused_widget_in(&self.root).and_then(|focused| {
                let cards = self.cards.borrow();
                for card in cards.iter() {
                    for (idx, row) in card.rows.iter().enumerate() {
                        if let Some(btn) = &row.action_btn {
                            if btn.upcast_ref::<gtk4::Widget>() == &focused {
                                return Some((card.plugin.clone(), idx));
                            }
                        }
                    }
                }
                None
            });

        self.clear_grid();
        let n = entries.len();
        let mut built_cards = Vec::with_capacity(n);
        for (i, entry) in entries.iter().enumerate() {
            let (card_box, card_widgets) = build_widget_card(entry);
            let col = if n == 1 { 0 } else { (i % 2) as i32 };
            let row = if n == 1 { 0 } else { (i / 2) as i32 };
            let span = if n == 1 || (n % 2 == 1 && i == n - 1) {
                2
            } else {
                1
            };
            self.grid.attach(&card_box, col, row, span, 1);
            built_cards.push(card_widgets);
        }

        if let Some((focus_plugin, focus_row)) = focused_key {
            if let Some(card) = built_cards.iter().find(|c| c.plugin == focus_plugin) {
                if let Some(btn) = card.rows.get(focus_row).and_then(|r| r.action_btn.as_ref()) {
                    btn.grab_focus();
                }
            }
        }
        *self.cards.borrow_mut() = built_cards;
    }

    fn clear_grid(&self) {
        self.cards.borrow_mut().clear();
        while let Some(child) = self.grid.first_child() {
            self.grid.remove(&child);
        }
    }
}

fn build_widget_card(entry: &HomeWidgetEntry) -> (gtk4::Box, CardWidgets) {
    let card = vbox(6);
    card.set_css_classes(&["na-widget", "na-plugin-widget-card"]);
    card.set_hexpand(true);
    card.set_valign(gtk4::Align::Start);

    let header_box = vbox(2);
    let title_line = hbox(6);
    let has_icon = !entry.widget.icon.is_empty();
    let icon_label = if has_icon {
        let ic = decorative_label(&["na-glyph", "na-dim"], &entry.widget.icon);
        ic.set_valign(gtk4::Align::Center);
        title_line.append(&ic);
        Some(ic)
    } else {
        None
    };

    let title_label = plain_label(&["na-widget-heading"], &entry.widget.title);
    title_label.set_xalign(0.0);
    title_label.set_hexpand(true);
    title_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    title_label.set_single_line_mode(true);
    title_line.append(&title_label);
    header_box.append(&title_line);

    // Compact attributed plugin source on its own line so narrow 190px cards never crush titles.
    let source_label = plain_label(&["na-plugin-source"], &entry.plugin);
    source_label.set_xalign(0.0);
    source_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    source_label.set_single_line_mode(true);
    header_box.append(&source_label);
    card.append(&header_box);

    let rows_box = vbox(4);
    let mut row_widgets = Vec::with_capacity(entry.widget.rows.len());
    for row in &entry.widget.rows {
        let key_label = plain_label(&["na-plugin-kv-key"], &row.key);
        key_label.set_xalign(0.0);
        key_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        key_label.set_single_line_mode(true);
        key_label.set_max_width_chars(18);

        let value_label = plain_label(&["na-plugin-kv-val"], &row.value);
        value_label.set_xalign(1.0);
        value_label.set_hexpand(true);
        value_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        value_label.set_single_line_mode(true);

        let live_action: LiveActionSlot = Rc::new(RefCell::new(None));

        if let Some(action) = row.action.as_ref() {
            *live_action.borrow_mut() = Some((
                entry.plugin.clone(),
                entry.widget.id.clone(),
                action.clone(),
            ));
            let inner = hbox(10);
            inner.append(&key_label);
            inner.append(&value_label);
            let cue = decorative_label(&["na-plugin-kv-cue"], g::CHEV_R);
            cue.set_valign(gtk4::Align::Center);
            inner.append(&cue);

            let btn = Button::new();
            btn.set_has_frame(false);
            btn.set_css_classes(&["na-plugin-kv-row", "na-plugin-kv-action"]);
            btn.set_cursor_from_name(Some("pointer"));
            btn.set_hexpand(true);
            btn.set_child(Some(&inner));
            let a11y =
                home_widget_row_accessible_label(&entry.widget.title, &entry.plugin, row, action);
            describe(&btn, &a11y);
            let slot = live_action.clone();
            btn.connect_clicked(move |_| {
                live_action_dispatch(&slot);
            });
            rows_box.append(&btn);
            row_widgets.push(KvRowWidgets {
                key_label,
                value_label,
                action_btn: Some(btn),
                live_action,
            });
        } else {
            let line = hbox(10);
            line.set_css_classes(&["na-plugin-kv-row"]);
            line.append(&key_label);
            line.append(&value_label);
            rows_box.append(&line);
            row_widgets.push(KvRowWidgets {
                key_label,
                value_label,
                action_btn: None,
                live_action,
            });
        }
    }
    card.append(&rows_box);

    (
        card,
        CardWidgets {
            plugin: entry.plugin.clone(),
            has_icon,
            icon_label,
            title_label,
            source_label,
            rows: row_widgets,
        },
    )
}

fn update_card_in_place(card: &CardWidgets, entry: &HomeWidgetEntry) {
    if let Some(ic) = &card.icon_label {
        set_label_text(ic, &entry.widget.icon);
    }
    set_label_text(&card.title_label, &entry.widget.title);
    set_label_text(&card.source_label, &entry.plugin);
    for (rw, row) in card.rows.iter().zip(&entry.widget.rows) {
        set_label_text(&rw.key_label, &row.key);
        set_label_text(&rw.value_label, &row.value);
        if let (Some(btn), Some(action)) = (&rw.action_btn, row.action.as_ref()) {
            *rw.live_action.borrow_mut() = Some((
                entry.plugin.clone(),
                entry.widget.id.clone(),
                action.clone(),
            ));
            let a11y =
                home_widget_row_accessible_label(&entry.widget.title, &entry.plugin, row, action);
            describe(btn, &a11y);
        }
    }
}

// ---------- Multi-activity drawer view (Tab::Plugins) ----------

struct ActivityRowWidgets {
    plugin: String,
    id: String,
    actionable: bool,
    icon_label: Label,
    title_label: Label,
    detail_label: Label,
    elapsed_label: Label,
    plugin_badge: Label,
    sandbox_badge: Label,
    urgent_badge: Label,
    action_cue_label: Option<Label>,
    action_btn: Option<Button>,
    live_action: LiveActionSlot,
}

/// Multi-activity drawer page displaying all active live activities across all
/// running plugins in deterministic priority order (`Board::sorted_activities`).
pub struct PluginsPage {
    root: gtk4::Box,
    subtitle: Label,
    list: gtk4::Box,
    empty: gtk4::Box,
    rows: RefCell<Vec<ActivityRowWidgets>>,
}

impl PluginsPage {
    pub fn build(app: &Application, shared: &Rc<Shared>) -> Self {
        let root = vbox(12);
        root.set_css_classes(&["na-panel-pad"]);

        let head = hbox(12);
        let title_col = vbox(4);
        title_col.add_css_class("na-page-head");
        title_col.set_hexpand(true);
        let title = plain_label(&["na-page-title"], "Live activities");
        title.set_xalign(0.0);
        let subtitle = plain_label(
            &["na-page-subtitle"],
            "Live updates from installed plugin packages.",
        );
        subtitle.set_xalign(0.0);
        subtitle.set_wrap(true);
        title_col.append(&title);
        title_col.append(&subtitle);
        head.append(&title_col);

        let manage = Button::with_label("Manage plugins");
        manage.set_css_classes(&["na-btn", "ghost"]);
        manage.set_valign(gtk4::Align::Center);
        manage.set_cursor_from_name(Some("pointer"));
        describe(&manage, "Open Preferences to manage installed plugins");
        {
            let app = app.clone();
            manage.connect_clicked(move |_| {
                super::preferences::show(&app);
            });
        }
        head.append(&manage);
        root.append(&head);

        let list = vbox(8);
        list.set_css_classes(&["na-activity-list"]);
        list.set_valign(gtk4::Align::Start);
        root.append(&list);

        let empty = super::empty_state(
            g::PUZZLE,
            "No live activities",
            "Active items from installed live-activity plugins appear here and on the island.",
        );
        root.append(&empty);

        let page = Self {
            root,
            subtitle,
            list,
            empty,
            rows: RefCell::new(Vec::new()),
        };
        page.reload(shared);
        page
    }

    pub fn root(&self) -> &gtk4::Box {
        &self.root
    }

    /// 1 Hz elapsed ticker when the Plugins tab is visible (in-place when structure matches).
    pub fn tick(&self, shared: &Rc<Shared>) {
        self.reload(shared);
    }

    /// Synchronize all active plugin items from `Shared` using deterministic
    /// priority order (`Board::sorted_activities`), updating in-place whenever
    /// the ordered `(plugin, id, actionable)` sequence is unchanged so 1 Hz
    /// ticks and status logs never steal keyboard focus.
    pub fn reload(&self, shared: &Rc<Shared>) {
        let now = super::now_secs();
        let (plugins_enabled, entries, sandboxes) = {
            let enabled = shared.cfg.borrow().features.plugins;
            let entries = if enabled {
                shared.plugins.borrow().sorted_activities(now)
            } else {
                Vec::new()
            };
            let sandboxes = shared.plugin_sandboxes.borrow().clone();
            (enabled, entries, sandboxes)
        };

        set_label_text(&self.subtitle, &activities_subtitle(&entries));

        if !plugins_enabled || entries.is_empty() {
            if !self.rows.borrow().is_empty() {
                self.clear_list();
            }
            self.list.set_visible(false);
            self.empty.set_visible(true);
            return;
        }

        self.empty.set_visible(false);
        self.list.set_visible(true);

        let same_shape = {
            let rows = self.rows.borrow();
            rows.len() == entries.len()
                && rows.iter().zip(&entries).all(|(row, entry)| {
                    row.plugin == entry.plugin
                        && row.id == entry.id
                        && row.actionable == entry.action.is_some()
                })
        };

        if same_shape {
            let rows = self.rows.borrow();
            for (row, entry) in rows.iter().zip(&entries) {
                let sbx = sandboxes.get(&entry.plugin).map(String::as_str);
                update_activity_row_in_place(row, entry, sbx);
            }
            return;
        }

        let focused_key: Option<(String, String)> =
            focused_widget_in(&self.root).and_then(|focused| {
                let rows = self.rows.borrow();
                for row in rows.iter() {
                    if let Some(btn) = &row.action_btn {
                        if btn.upcast_ref::<gtk4::Widget>() == &focused {
                            return Some((row.plugin.clone(), row.id.clone()));
                        }
                    }
                }
                None
            });

        self.clear_list();
        let mut built = Vec::with_capacity(entries.len());
        for entry in &entries {
            let sbx = sandboxes.get(&entry.plugin).map(String::as_str);
            let (widget, row) = build_activity_row(entry, sbx);
            self.list.append(&widget);
            built.push(row);
        }

        if let Some((focus_plugin, focus_id)) = focused_key {
            if let Some(row) = built
                .iter()
                .find(|r| r.plugin == focus_plugin && r.id == focus_id)
            {
                if let Some(btn) = &row.action_btn {
                    btn.grab_focus();
                }
            }
        }
        *self.rows.borrow_mut() = built;
    }

    fn clear_list(&self) {
        self.rows.borrow_mut().clear();
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
    }
}

fn build_activity_row(
    entry: &ActivityEntry,
    sandbox: Option<&str>,
) -> (gtk4::Widget, ActivityRowWidgets) {
    let body = hbox(10);
    body.set_hexpand(true);

    let icon_label = decorative_label(&["na-glyph", "na-dim"], &entry.icon);
    icon_label.set_valign(gtk4::Align::Start);
    body.append(&icon_label);

    let text_col = vbox(4);
    text_col.set_hexpand(true);

    let top = hbox(8);
    let title_label = plain_label(&["na-activity-title"], &entry.title);
    title_label.set_xalign(0.0);
    title_label.set_hexpand(true);
    title_label.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    title_label.set_single_line_mode(true);
    top.append(&title_label);

    let elapsed_label = plain_label(
        &["na-activity-elapsed"],
        entry.elapsed.as_deref().unwrap_or(""),
    );
    elapsed_label.set_valign(gtk4::Align::Center);
    elapsed_label.set_visible(entry.elapsed.is_some());
    top.append(&elapsed_label);
    text_col.append(&top);

    let detail_label = plain_label(&["na-activity-detail"], &entry.detail);
    detail_label.set_xalign(0.0);
    detail_label.set_wrap(true);
    detail_label.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    detail_label.set_visible(!entry.detail.is_empty());
    text_col.append(&detail_label);

    let meta = hbox(6);
    let plugin_badge = plain_label(&["na-plugin-sandbox"], &entry.plugin);
    plugin_badge.set_ellipsize(gtk4::pango::EllipsizeMode::End);
    plugin_badge.set_max_width_chars(24);
    meta.append(&plugin_badge);

    let sandbox_badge = plain_label(&["na-plugin-sandbox"], sandbox.unwrap_or(""));
    sandbox_badge.set_visible(sandbox.is_some());
    meta.append(&sandbox_badge);

    let urgent_badge = plain_label(&["na-activity-urgent"], "Urgent");
    urgent_badge.set_visible(entry.urgent);
    meta.append(&urgent_badge);

    let live_action: LiveActionSlot = Rc::new(RefCell::new(None));
    let mut action_cue_widget = None;

    if let Some(action) = entry.action.as_ref() {
        *live_action.borrow_mut() = Some((entry.plugin.clone(), entry.id.clone(), action.clone()));
        let cue = plain_label(&["na-activity-action-cue"], action_cue_label(action));
        cue.set_halign(gtk4::Align::End);
        cue.set_hexpand(true);
        meta.append(&cue);
        action_cue_widget = Some(cue);
    }

    text_col.append(&meta);
    body.append(&text_col);

    if let Some(action) = entry.action.as_ref() {
        let btn = Button::new();
        btn.set_has_frame(false);
        btn.set_css_classes(&["na-activity-row", "na-activity-actionable"]);
        btn.set_cursor_from_name(Some("pointer"));
        btn.set_hexpand(true);
        btn.set_child(Some(&body));
        let a11y = activity_action_accessible_label(entry, sandbox, action);
        describe(&btn, &a11y);
        let slot = live_action.clone();
        btn.connect_clicked(move |_| {
            live_action_dispatch(&slot);
        });
        let row = ActivityRowWidgets {
            plugin: entry.plugin.clone(),
            id: entry.id.clone(),
            actionable: true,
            icon_label,
            title_label,
            detail_label,
            elapsed_label,
            plugin_badge,
            sandbox_badge,
            urgent_badge,
            action_cue_label: action_cue_widget,
            action_btn: Some(btn.clone()),
            live_action,
        };
        (btn.upcast(), row)
    } else {
        body.set_css_classes(&["na-activity-row"]);
        let row = ActivityRowWidgets {
            plugin: entry.plugin.clone(),
            id: entry.id.clone(),
            actionable: false,
            icon_label,
            title_label,
            detail_label,
            elapsed_label,
            plugin_badge,
            sandbox_badge,
            urgent_badge,
            action_cue_label: None,
            action_btn: None,
            live_action,
        };
        (body.upcast(), row)
    }
}

fn update_activity_row_in_place(
    row: &ActivityRowWidgets,
    entry: &ActivityEntry,
    sandbox: Option<&str>,
) {
    set_label_text(&row.icon_label, &entry.icon);
    set_label_text(&row.title_label, &entry.title);
    set_label_text(&row.detail_label, &entry.detail);
    row.detail_label.set_visible(!entry.detail.is_empty());
    if let Some(elapsed) = &entry.elapsed {
        set_label_text(&row.elapsed_label, elapsed);
        row.elapsed_label.set_visible(true);
    } else {
        set_label_text(&row.elapsed_label, "");
        row.elapsed_label.set_visible(false);
    }
    set_label_text(&row.plugin_badge, &entry.plugin);
    if let Some(sbx) = sandbox {
        set_label_text(&row.sandbox_badge, sbx);
        row.sandbox_badge.set_visible(true);
    } else {
        set_label_text(&row.sandbox_badge, "");
        row.sandbox_badge.set_visible(false);
    }
    row.urgent_badge.set_visible(entry.urgent);

    if let (Some(btn), Some(action)) = (&row.action_btn, entry.action.as_ref()) {
        *row.live_action.borrow_mut() =
            Some((entry.plugin.clone(), entry.id.clone(), action.clone()));
        if let Some(cue) = &row.action_cue_label {
            set_label_text(cue, action_cue_label(action));
        }
        let a11y = activity_action_accessible_label(entry, sandbox, action);
        describe(btn, &a11y);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::host::Update;
    use crate::plugins::loader::PluginSummary;
    use crate::plugins::manifest::Slot;
    use crate::plugins::protocol::{Activity, HomeWidget};
    use crate::plugins::Board;

    #[test]
    fn sandbox_badge_and_inventory_map_ignore_invalid_packages() {
        assert_eq!(
            sandbox_badge_text(Some(SandboxMode::None), &[]),
            Some("Unsandboxed")
        );
        assert_eq!(
            sandbox_badge_text(Some(SandboxMode::Strict), &[]),
            Some("Sandbox: strict")
        );
        assert_eq!(
            sandbox_badge_text(Some(SandboxMode::Strict), &[Permission::Network]),
            Some("Sandbox: strict (network)")
        );
        assert_eq!(sandbox_badge_text(None, &[]), None);

        let inv = PluginInventory {
            plugins_enabled: true,
            require_sandbox: false,
            sandbox_available: true,
            sandbox_error: None,
            root_error: None,
            plugins: vec![
                PluginSummary {
                    name: "net-strict".into(),
                    version: Some("1.0".into()),
                    description: String::new(),
                    api: Some(2),
                    slot: Some(Slot::LiveActivity),
                    sandbox: Some(SandboxMode::Strict),
                    permissions: vec![Permission::Network],
                    enabled: true,
                    state: PluginRunState::Running,
                    last_log: None,
                },
                PluginSummary {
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
                },
            ],
        };
        let map = sandbox_map_from_inventory(&inv);
        assert_eq!(
            map.get("net-strict").map(String::as_str),
            Some("Sandbox: strict (network)")
        );
        assert!(!map.contains_key("broken"));
    }

    #[test]
    fn wcag_accessible_labels_include_context_host_and_exclude_1hz_ticker() {
        let mut board = Board::default();
        board.apply(Update::Upsert {
            plugin: "ci-watch".into(),
            activity: Activity {
                id: "pr-7".into(),
                icon: String::new(),
                title: "Build failing".into(),
                detail: "naarchy main".into(),
                started_at: Some(900),
                priority: 80,
                action: Some(Action::Url(
                    "https://github.com/michaelmonetized/naarchy".into(),
                )),
            },
        });
        let entries = board.sorted_activities(1042);
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        assert!(e.urgent);
        assert_eq!(e.elapsed.as_deref(), Some("2m"));

        let label = activity_action_accessible_label(
            e,
            Some("Sandbox: strict (network)"),
            e.action.as_ref().unwrap(),
        );
        assert!(label.contains("Build failing · naarchy main"), "{label}");
        assert!(label.contains("Urgent"), "{label}");
        assert!(label.contains("Plugin: ci-watch"), "{label}");
        assert!(label.contains("Sandbox: strict (network)"), "{label}");
        assert!(label.contains("open link (github.com)"), "{label}");
        assert!(!label.contains("2m"), "must omit 1Hz ticker: {label}");
        assert_eq!(action_cue_label(e.action.as_ref().unwrap()), "Open link");

        let row = HomeWidgetRow {
            key: "Deploy".into(),
            value: "v0.5.4 · 日本語🚀".into(),
            action: Some(Action::Invoke {
                token: "refresh-deploy".into(),
            }),
        };
        let row_label = home_widget_row_accessible_label(
            "Production",
            "deploy-card",
            &row,
            row.action.as_ref().unwrap(),
        );
        assert!(
            row_label.contains("Production (deploy-card)"),
            "{row_label}"
        );
        assert!(
            row_label.contains("Deploy: v0.5.4 · 日本語🚀"),
            "{row_label}"
        );
        assert!(row_label.contains("run plugin action"), "{row_label}");
        assert_eq!(action_cue_label(row.action.as_ref().unwrap()), "Run action");
    }

    #[test]
    fn activities_subtitle_summarizes_counts_and_utf8_safely() {
        let mut board = Board::default();
        assert_eq!(
            activities_subtitle(&board.sorted_activities(100)),
            "Live updates from installed plugin packages."
        );
        board.apply(Update::Upsert {
            plugin: "t3-live".into(),
            activity: Activity {
                id: "1".into(),
                icon: String::new(),
                title: "Build".into(),
                detail: String::new(),
                started_at: None,
                priority: 40,
                action: None,
            },
        });
        assert_eq!(
            activities_subtitle(&board.sorted_activities(100)),
            "1 active item from t3-live"
        );
        board.apply(Update::Upsert {
            plugin: "t3-live".into(),
            activity: Activity {
                id: "2".into(),
                icon: String::new(),
                title: "Test".into(),
                detail: String::new(),
                started_at: None,
                priority: 40,
                action: None,
            },
        });
        assert_eq!(
            activities_subtitle(&board.sorted_activities(100)),
            "2 active items from t3-live"
        );
        board.apply(Update::Upsert {
            plugin: "alpha".into(),
            activity: Activity {
                id: "a".into(),
                icon: String::new(),
                title: "Deploy".into(),
                detail: String::new(),
                started_at: None,
                priority: 60,
                action: None,
            },
        });
        assert_eq!(
            activities_subtitle(&board.sorted_activities(100)),
            "3 active items across 2 plugins"
        );

        // Home widgets stay strictly separate from activity subtitle counts.
        board.apply(Update::UpsertWidget {
            plugin: "stats".into(),
            widget: HomeWidget {
                id: "widget".into(),
                icon: String::new(),
                title: "Stats".into(),
                priority: 50,
                rows: vec![HomeWidgetRow {
                    key: "CPU".into(),
                    value: "12%".into(),
                    action: None,
                }],
            },
        });
        assert_eq!(
            activities_subtitle(&board.sorted_activities(100)),
            "3 active items across 2 plugins"
        );
    }
}
