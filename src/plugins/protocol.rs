//! The plugin wire protocol: newline-delimited JSON (`api = 1` and `api = 2`).
//!
//! Host → plugin (stdin):
//! - Always starts with one `hello` line carrying the negotiated `api` (`1` or `2`).
//! - For `api = 1`, nothing else is sent; stdin EOF means the host has gone away.
//! - For `api = 2`, user clicks on `kind = "invoke"` activities also deliver one
//!   non-blocking `{"type":"invoke","id":...,"token":...,"seq":...}` line per click.
//!
//! Plugin → host (stdout), one object per line:
//!
//! For `slot = "live-activity"` (`api = 1` or `2`):
//! ```json
//! {"type":"activity","id":"run-1","icon":"","title":"naarchy","detail":"running","started_at":1790000000,"priority":40}
//! {"type":"activity","id":"pr-12","title":"CI failed","detail":"naarchy #12","action":{"kind":"url","url":"https://github.com/..."}}
//! {"type":"activity","id":"t3-9","title":"t3-live","detail":"needs approval","action":{"kind":"invoke","token":"focus-9"}}
//! {"type":"clear","id":"run-1"}
//! {"type":"clear"}
//! {"type":"log","level":"warn","message":"token expired"}
//! ```
//!
//! For `slot = "home-widget"` (`api = 2` only):
//! ```json
//! {"type":"widget","id":"sys","title":"System","priority":40,"rows":[{"key":"CPU","value":"18%"},{"key":"Deploy","value":"green","action":{"kind":"url","url":"https://example.com"}}]}
//! {"type":"clear"}
//! {"type":"log","level":"info","message":"refreshed"}
//! ```
//!
//! `activity` inserts or replaces one live activity by `id`. `widget` replaces
//! the plugin's compact Home card (up to 8 bounded plain-text key/value rows).
//! Naarchy renders the elapsed time from `started_at` itself, so a plugin only
//! writes when something changes. Lines over 16 KiB, unknown types, cross-slot
//! messages, and malformed JSON are dropped; text is sanitized and trimmed.

use super::manifest;
use serde::{Deserialize, Serialize};
use std::net::{Ipv4Addr, Ipv6Addr};

pub const MAX_LINE_BYTES: usize = 16 * 1024;
/// Activities beyond this per plugin are ignored, so one plugin cannot
/// grow the host's memory or crowd out everything else.
pub const MAX_ACTIVITIES_PER_PLUGIN: usize = 8;
/// Hard cap on key/value rows emitted by one `slot = "home-widget"` plugin.
pub const MAX_WIDGET_ROWS: usize = 8;
pub const MAX_ID_BYTES: usize = 128;
pub const MAX_INVOKE_TOKEN_BYTES: usize = 128;
pub const MAX_ACTION_URL_BYTES: usize = 2048;
pub const MAX_STATUS_LOG_CHARS: usize = 160;
pub const MAX_WIDGET_KEY: usize = 32;
pub const MAX_WIDGET_VALUE: usize = 96;
const MAX_ICON: usize = 4;
const MAX_TITLE: usize = 48;
const MAX_DETAIL: usize = 96;
const MAX_TAG_STRIP_PASSES: usize = 8;
pub const DEFAULT_WIDGET_ID: &str = "widget";

#[derive(Debug, Serialize)]
pub struct Hello<'a> {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub api: u32,
    pub naarchy: &'static str,
    pub plugin: &'a str,
}

impl<'a> Hello<'a> {
    pub fn new(api: u32, plugin: &'a str) -> Self {
        Self {
            kind: "hello",
            api,
            naarchy: env!("CARGO_PKG_VERSION"),
            plugin,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct InvokeEvent<'a> {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub id: &'a str,
    pub token: &'a str,
    pub seq: u64,
}

impl<'a> InvokeEvent<'a> {
    pub fn new(id: &'a str, token: &'a str, seq: u64) -> Self {
        Self {
            kind: "invoke",
            id,
            token,
            seq,
        }
    }
}

/// Validated API 2 click action attached to a live activity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Url(String),
    Invoke { token: String },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum WireAction {
    Url { url: String },
    Invoke { token: String },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireWidgetRow {
    key: String,
    value: String,
    #[serde(default)]
    action: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireWidget {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    icon: String,
    title: String,
    #[serde(default)]
    priority: Option<u8>,
    rows: Vec<WireWidgetRow>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Wire {
    Activity {
        id: String,
        #[serde(default)]
        icon: String,
        title: String,
        #[serde(default)]
        detail: String,
        #[serde(default)]
        started_at: Option<u64>,
        #[serde(default)]
        priority: Option<u8>,
        #[serde(default)]
        action: Option<serde_json::Value>,
    },
    Widget(WireWidget),
    Clear {
        #[serde(default)]
        id: Option<String>,
    },
    Log {
        #[serde(default)]
        level: String,
        message: String,
    },
}

/// One live activity, already bounded for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    pub id: String,
    pub icon: String,
    pub title: String,
    pub detail: String,
    pub started_at: Option<u64>,
    /// 0-100. 50 and above outranks parked files and music on the island.
    pub priority: u8,
    /// Optional validated API 2 click action (`None` for `api = 1`).
    pub action: Option<Action>,
}

/// One bounded plain-text key/value row inside a `slot = "home-widget"` card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeWidgetRow {
    pub key: String,
    pub value: String,
    /// Optional validated API 2 click action (`url` or `invoke`).
    pub action: Option<Action>,
}

/// One compact Home widget card emitted by a `slot = "home-widget"` (`api = 2`) plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeWidget {
    pub id: String,
    pub icon: String,
    pub title: String,
    /// 0-100, default 40. Higher priority sorts earlier on Home.
    pub priority: u8,
    pub rows: Vec<HomeWidgetRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Upsert(Activity),
    UpsertWidget(HomeWidget),
    Clear(Option<String>),
    Log { level: log::Level, message: String },
}

pub(crate) fn is_bidi_or_zero_width(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

fn has_unsafe_token_char(c: char) -> bool {
    c.is_control() || is_bidi_or_zero_width(c)
}

/// Strip ANSI escape sequences (CSI, 8-bit C1 CSI, OSC, DCS/SOS/PM/APC, 2-byte
/// ESC sequences), Unicode bidi controls, and zero-width formatters BEFORE
/// replacing remaining control characters with spaces.
pub(crate) fn strip_ansi_and_controls(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    // CSI: parameter/intermediate bytes 0x20..=0x3F until final 0x40..=0x7E
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    // OSC: terminated by BEL (\x07) or ST (\x1b\\)
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' {
                            break;
                        }
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some('P' | 'X' | '^' | '_') => {
                    chars.next();
                    // DCS / SOS / PM / APC string: terminated by ST (\x1b\\)
                    while let Some(ch) = chars.next() {
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(next) if (' '..='/').contains(&next) => {
                    chars.next();
                    // nF escape sequence: intermediate 0x20..=0x2F followed by final 0x30..=0x7E
                    for ch in chars.by_ref() {
                        if ('0'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(next) if ('0'..='~').contains(&next) => {
                    chars.next();
                }
                _ => {}
            }
            continue;
        }
        if c == '\u{009B}' {
            // 8-bit C1 CSI
            for ch in chars.by_ref() {
                if ('@'..='~').contains(&ch) {
                    break;
                }
            }
            continue;
        }
        if is_bidi_or_zero_width(c) {
            continue;
        }
        if c.is_control() {
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out
}

fn truncate_chars(clean: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if clean.chars().count() <= max_chars {
        clean.to_string()
    } else {
        let mut out: String = clean.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn clip(s: &str, max_chars: usize) -> String {
    let stripped = strip_ansi_and_controls(s);
    truncate_chars(stripped.trim(), max_chars)
}

/// Strip well-formed HTML/Pango tags (`<tag ...>`, `</tag>`, `<b/attr=...>`),
/// comments (`<!-- ... -->`), and processing instructions (`<? ... ?>`) in one
/// strict O(n) pass.
///
/// Tracks single/double quotes inside attributes so `>` inside a quoted value
/// does not terminate the tag early, while aborting unquoted scans on nested
/// `<` so every byte is visited at most 3 times (unquoted + at most one
/// unclosed `'` + at most one unclosed `"`). Non-tag literals such as `< 5ms`,
/// `<3`, `x <= 10`, and unclosed malformed tags stay literal and are rendered
/// safely with GTK4 `use_markup = false`. HTML entities are never decoded.
fn strip_markup_tags_once(s: &str) -> (String, bool) {
    let bytes = s.as_bytes();
    let Some(last_gt) = bytes.iter().rposition(|&b| b == b'>') else {
        return (s.to_string(), false);
    };

    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let mut emit_from = 0usize;
    let mut removed = false;
    let mut no_comment_end = false;
    let mut no_pi_end = false;

    while i <= last_gt {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }

        // HTML comment: <!-- ... -->
        if !no_comment_end && bytes[i..].starts_with(b"<!--") {
            if let Some(rel) = s[i + 4..].find("-->") {
                out.push_str(&s[emit_from..i]);
                i = i + 4 + rel + 3;
                emit_from = i;
                removed = true;
                continue;
            }
            no_comment_end = true;
            i += 1;
            continue;
        }

        // XML/Pango processing instruction: <? ... ?>
        if !no_pi_end && bytes[i..].starts_with(b"<?") {
            if let Some(rel) = s[i + 2..].find("?>") {
                out.push_str(&s[emit_from..i]);
                i = i + 2 + rel + 2;
                emit_from = i;
                removed = true;
                continue;
            }
            no_pi_end = true;
            i += 1;
            continue;
        }

        // Tag: </?[A-Za-z][A-Za-z0-9:_-]*([\s/][^<>]*)?>
        let mut j = i + 1;
        if j <= last_gt && bytes[j] == b'/' {
            j += 1;
        }
        if j <= last_gt && bytes[j].is_ascii_alphabetic() {
            j += 1;
            while j <= last_gt
                && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b':' | b'_' | b'-'))
            {
                j += 1;
            }
            if j <= last_gt && bytes[j] == b'>' {
                out.push_str(&s[emit_from..i]);
                i = j + 1;
                emit_from = i;
                removed = true;
                continue;
            }
            if j <= last_gt && (bytes[j].is_ascii_whitespace() || bytes[j] == b'/') {
                let mut k = j + 1;
                let mut quote: Option<u8> = None;
                let mut closed_at = None;
                while k <= last_gt {
                    let b = bytes[k];
                    match quote {
                        Some(q) if b == q => quote = None,
                        Some(_) => {}
                        None if b == b'"' || b == b'\'' => quote = Some(b),
                        None if b == b'>' => {
                            closed_at = Some(k);
                            break;
                        }
                        None if b == b'<' => break,
                        None => {}
                    }
                    k += 1;
                }
                if let Some(end) = closed_at {
                    out.push_str(&s[emit_from..i]);
                    i = end + 1;
                    emit_from = i;
                    removed = true;
                    continue;
                }
            }
        }
        i += 1;
    }

    if !removed {
        return (s.to_string(), false);
    }
    out.push_str(&s[emit_from..]);
    (out, true)
}

/// Iteratively strip markup tags up to [`MAX_TAG_STRIP_PASSES`].
/// Returns `None` (fail closed) if matched tags still remain after the pass cap
/// (defeating deeply nested `<sc<script>ript>` smuggling without quadratic CPU).
pub(crate) fn strip_markup_tags_bounded(s: &str) -> Option<String> {
    let mut cur = s.to_string();
    for _ in 0..MAX_TAG_STRIP_PASSES {
        let (next, removed) = strip_markup_tags_once(&cur);
        if !removed {
            return Some(next);
        }
        cur = next;
    }
    let (_, still_has_tags) = strip_markup_tags_once(&cur);
    if still_has_tags {
        None
    } else {
        Some(cur)
    }
}

/// Sanitize plain text for `slot = "home-widget"` fields: strip ANSI/OSC/C1-CSI,
/// bidi/zero-width/control chars, strip bounded HTML/Pango tags (failing closed
/// if adversarial nesting exceeds [`MAX_TAG_STRIP_PASSES`]), collapse whitespace,
/// and truncate safely on char boundaries.
pub(crate) fn sanitize_widget_text(s: &str, max_chars: usize) -> Option<String> {
    let pre = strip_ansi_and_controls(s);
    let untagged = strip_markup_tags_bounded(&pre)?;
    Some(sanitize_status_line(&untagged, max_chars))
}

/// Extract a compact host[:port] display label from a validated HTTP(S) action URL
/// for transparent plain-text tooltips and screen-reader descriptions.
pub fn url_display_host(url: &str) -> Option<String> {
    let valid = validate_action_url(url).ok()?;
    let rest = valid
        .strip_prefix("https://")
        .or_else(|| valid.strip_prefix("http://"))?;
    let split_at = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..split_at];
    (!authority.is_empty()).then(|| truncate_chars(authority, 64))
}

/// Sanitize a UI status/log/metadata string: strip ANSI/OSC/C1-CSI escapes,
/// bidi overrides, zero-width formatters, and control chars; collapse whitespace;
/// and truncate safely on char boundaries.
pub(crate) fn sanitize_status_line(s: &str, max_chars: usize) -> String {
    let stripped = strip_ansi_and_controls(s);
    let mut collapsed = String::with_capacity(stripped.len());
    let mut prev_ws = false;
    for c in stripped.trim().chars() {
        if c.is_whitespace() {
            if !prev_ws {
                collapsed.push(' ');
                prev_ws = true;
            }
        } else {
            collapsed.push(c);
            prev_ws = false;
        }
    }
    truncate_chars(&collapsed, max_chars)
}

/// Validate a plugin activity identifier (shared between parse time and `Host::invoke`).
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.trim().is_empty()
        && id.len() <= MAX_ID_BYTES
        && !id.chars().any(has_unsafe_token_char)
}

/// Validate a plugin `kind = "invoke"` token (1..=128 bytes, non-blank, no control/bidi chars).
pub fn validate_invoke_token(token: &str) -> Result<String, &'static str> {
    if token.is_empty() || token.trim().is_empty() {
        return Err("invoke token must not be empty");
    }
    if token.len() > MAX_INVOKE_TOKEN_BYTES {
        return Err("invoke token exceeds 128 bytes");
    }
    if token.chars().any(has_unsafe_token_char) {
        return Err("invoke token contains disallowed control characters");
    }
    Ok(token.to_string())
}

fn validate_port(port: &str) -> Result<u16, &'static str> {
    if !(1..=5).contains(&port.len())
        || port.starts_with('0')
        || !port.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("invalid port in action URL");
    }
    port.parse::<u16>()
        .ok()
        .filter(|&p| p >= 1)
        .ok_or("port out of range in action URL")
}

fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return false;
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return false;
        }
    }
    true
}

/// Strictly validate an API 2 `kind = "url"` action target.
///
/// Allows only exact lowercase `https://` or `http://`, strictly printable ASCII
/// graphic bytes (`0x21..=0x7E`), bounded to [`MAX_ACTION_URL_BYTES`], with no
/// leading `-`, no control/whitespace/bidi/unsafe characters, no `@` userinfo in
/// the authority, and a valid IPv4, bracketed IPv6, or RFC 1123 hostname (plus
/// optional pure-digit port `1..=65535`).
pub fn validate_action_url(raw: &str) -> Result<String, &'static str> {
    if raw.is_empty() {
        return Err("action URL must not be empty");
    }
    if raw.len() > MAX_ACTION_URL_BYTES {
        return Err("action URL exceeds 2048 bytes");
    }
    if raw.starts_with('-') {
        return Err("action URL must not start with '-'");
    }
    if !raw.bytes().all(|b| {
        b.is_ascii_graphic()
            && !matches!(
                b,
                b'\\' | b'<' | b'>' | b'"' | b'`' | b'^' | b'{' | b'|' | b'}'
            )
    }) {
        return Err("action URL contains disallowed characters");
    }
    let rest = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .ok_or("action URL must use http:// or https://")?;
    let split_at = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(split_at);
    if authority.is_empty() {
        return Err("action URL is missing a host");
    }
    if authority.contains('@') {
        return Err("action URL must not include authority userinfo");
    }
    if tail.bytes().any(|b| matches!(b, b'[' | b']')) {
        return Err("action URL path contains raw brackets");
    }
    if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6_str, after_close)) = after_open.split_once(']') else {
            return Err("unclosed IPv6 literal in action URL");
        };
        if ipv6_str.is_empty() || ipv6_str.contains('%') || ipv6_str.parse::<Ipv6Addr>().is_err() {
            return Err("invalid IPv6 host in action URL");
        }
        if !after_close.is_empty() {
            let Some(port) = after_close.strip_prefix(':') else {
                return Err("unexpected characters after IPv6 host in action URL");
            };
            validate_port(port)?;
        }
    } else {
        if authority.bytes().any(|b| matches!(b, b'[' | b']')) {
            return Err("unexpected bracket in action URL host");
        }
        let host = match authority.split_once(':') {
            Some((h, port)) => {
                validate_port(port)?;
                h
            }
            None => authority,
        };
        if host.parse::<Ipv4Addr>().is_err() && !is_valid_hostname(host) {
            return Err("invalid host in action URL");
        }
    }
    Ok(raw.to_string())
}

fn parse_action_value(value: serde_json::Value) -> Option<Action> {
    if value.is_null() {
        return None;
    }
    let wire: WireAction = match serde_json::from_value(value) {
        Ok(wire) => wire,
        Err(_) => {
            log::debug!("ignoring malformed or unsupported plugin action");
            return None;
        }
    };
    match wire {
        WireAction::Url { url } => match validate_action_url(&url) {
            Ok(valid) => Some(Action::Url(valid)),
            Err(reason) => {
                log::debug!("ignoring disallowed plugin URL action: {reason}");
                None
            }
        },
        WireAction::Invoke { token } => match validate_invoke_token(&token) {
            Ok(valid) => Some(Action::Invoke { token: valid }),
            Err(reason) => {
                log::debug!("ignoring invalid plugin invoke action: {reason}");
                None
            }
        },
    }
}

/// Decode one stdout line for a specific negotiated plugin API version and slot.
/// `None` means the line is ignored.
/// - `slot = "live-activity"` accepts `activity`, `clear`, and `log` (ignores `widget`).
///   Under `api = 1`, `action` payloads are ignored.
/// - `slot = "home-widget"` (`api = 2` only) accepts `widget`, `clear`, and `log`
///   (ignores `activity`).
pub fn parse_line_for(line: &str, api: u32, slot: manifest::Slot) -> Option<Message> {
    if line.len() > MAX_LINE_BYTES || line.trim().is_empty() {
        return None;
    }
    match serde_json::from_str::<Wire>(line).ok()? {
        Wire::Activity {
            id,
            icon,
            title,
            detail,
            started_at,
            priority,
            action,
        } => {
            if slot != manifest::Slot::LiveActivity {
                return None;
            }
            if !valid_id(&id) {
                return None;
            }
            let title = clip(&title, MAX_TITLE);
            if title.is_empty() {
                return None;
            }
            let action = if api >= manifest::API_V2 {
                action.and_then(parse_action_value)
            } else {
                None
            };
            Some(Message::Upsert(Activity {
                id,
                icon: clip(&icon, MAX_ICON),
                title,
                detail: clip(&detail, MAX_DETAIL),
                started_at,
                priority: priority.unwrap_or(40).min(100),
                action,
            }))
        }
        Wire::Widget(widget) => {
            if slot != manifest::Slot::HomeWidget || api < manifest::API_V2 {
                return None;
            }
            // Enforce row count bounds BEFORE sanitizing any strings.
            if widget.rows.is_empty() || widget.rows.len() > MAX_WIDGET_ROWS {
                return None;
            }
            let id = match widget.id {
                Some(raw) if valid_id(&raw) => raw,
                Some(_) => return None,
                None => DEFAULT_WIDGET_ID.to_string(),
            };
            let title = sanitize_widget_text(&widget.title, MAX_TITLE)?;
            if title.is_empty() {
                return None;
            }
            let icon = sanitize_widget_text(&widget.icon, MAX_ICON)?;
            let mut rows = Vec::with_capacity(widget.rows.len());
            for raw_row in widget.rows {
                let key = sanitize_widget_text(&raw_row.key, MAX_WIDGET_KEY)?;
                let value = sanitize_widget_text(&raw_row.value, MAX_WIDGET_VALUE)?;
                if key.is_empty() || value.is_empty() {
                    return None;
                }
                let action = raw_row.action.and_then(parse_action_value);
                rows.push(HomeWidgetRow { key, value, action });
            }
            Some(Message::UpsertWidget(HomeWidget {
                id,
                icon,
                title,
                priority: widget.priority.unwrap_or(40).min(100),
                rows,
            }))
        }
        Wire::Clear { id } => {
            let id = match id {
                Some(raw) if valid_id(&raw) => Some(raw),
                Some(_) => return None,
                None => None,
            };
            Some(Message::Clear(id))
        }
        Wire::Log { level, message } => Some(Message::Log {
            level: match level.as_str() {
                "error" => log::Level::Error,
                "warn" | "warning" => log::Level::Warn,
                "debug" => log::Level::Debug,
                _ => log::Level::Info,
            },
            message: clip(&message, 512),
        }),
    }
}

/// Decode one stdout line for a live-activity plugin at `api`.
/// `None` means the line is ignored. Under `api = 1`, `action` payloads are ignored.
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_line_for_api(line: &str, api: u32) -> Option<Message> {
    parse_line_for(line, api, manifest::Slot::LiveActivity)
}

/// Decode one stdout line using the highest supported API revision.
#[cfg(test)]
pub fn parse_line(line: &str) -> Option<Message> {
    parse_line_for_api(line, manifest::API_V2)
}

/// Compact elapsed label for the island: `42s`, `12m`, `1h04m`, `3d`.
pub fn elapsed_label(started_at: u64, now: u64) -> String {
    let secs = now.saturating_sub(started_at);
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60),
        _ => format!("{}d", secs / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_round_trip_with_defaults() {
        let m = parse_line(r#"{"type":"activity","id":"a","title":"naarchy"}"#).unwrap();
        assert_eq!(
            m,
            Message::Upsert(Activity {
                id: "a".into(),
                icon: String::new(),
                title: "naarchy".into(),
                detail: String::new(),
                started_at: None,
                priority: 40,
                action: None,
            })
        );
    }

    #[test]
    fn api_v1_ignores_actions_while_api_v2_parses_valid_actions() {
        let url_line = r#"{"type":"activity","id":"pr-12","title":"CI failed","detail":"naarchy #12","action":{"kind":"url","url":"https://github.com/michaelmonetized/naarchy"}}"#;
        let inv_line = r#"{"type":"activity","id":"t3-9","title":"t3-live","detail":"needs approval","action":{"kind":"invoke","token":"focus-9"}}"#;

        // API 1 keeps the text activity but strips both url and invoke actions.
        let Some(Message::Upsert(a1_url)) = parse_line_for_api(url_line, manifest::API_V1) else {
            panic!("expected api 1 activity");
        };
        assert_eq!(a1_url.action, None);
        let Some(Message::Upsert(a1_inv)) = parse_line_for_api(inv_line, manifest::API_V1) else {
            panic!("expected api 1 activity");
        };
        assert_eq!(a1_inv.action, None);

        // API 2 preserves validated url & invoke actions.
        let Some(Message::Upsert(a2_url)) = parse_line_for_api(url_line, manifest::API_V2) else {
            panic!("expected api 2 url activity");
        };
        assert_eq!(
            a2_url.action,
            Some(Action::Url(
                "https://github.com/michaelmonetized/naarchy".into()
            ))
        );
        let Some(Message::Upsert(a2_inv)) = parse_line_for_api(inv_line, manifest::API_V2) else {
            panic!("expected api 2 invoke activity");
        };
        assert_eq!(
            a2_inv.action,
            Some(Action::Invoke {
                token: "focus-9".into()
            })
        );
    }

    #[test]
    fn invalid_or_unknown_actions_degrade_safely_to_none_under_api_v2() {
        for line in [
            r#"{"type":"activity","id":"a","title":"t","action":null}"#,
            r#"{"type":"activity","id":"a","title":"t","action":{"kind":"exec","cmd":"rm -rf /"}}"#,
            r#"{"type":"activity","id":"a","title":"t","action":{"kind":"url","url":"file:///etc/passwd"}}"#,
            r#"{"type":"activity","id":"a","title":"t","action":{"kind":"url","url":"https://example.com","extra":true}}"#,
            r#"{"type":"activity","id":"a","title":"t","action":{"kind":"invoke","token":"bad\ntoken"}}"#,
            r#"{"type":"activity","id":"a","title":"t","action":{"kind":"invoke","token":"ok","extra":1}}"#,
            r#"{"type":"activity","id":"a","title":"t","action":{"kind":"url"}}"#,
            r#"{"type":"activity","id":"a","title":"t","action":"not-an-object"}"#,
        ] {
            let Some(Message::Upsert(act)) = parse_line_for_api(line, manifest::API_V2) else {
                panic!("expected activity with degraded action for {line}");
            };
            assert_eq!(act.action, None, "must strip disallowed action: {line}");
        }
    }

    #[test]
    fn url_validation_allowlist_and_rejection_edge_cases() {
        // Valid HTTP/HTTPS URLs including localhost, IPv4, IPv6, ports, and @ in path/query/fragment.
        for good in [
            "https://github.com/michaelmonetized/naarchy",
            "http://127.0.0.1:3773/thread/abc-123",
            "http://localhost:8080/status?ok=1#top",
            "http://[::1]:3773/api",
            "https://[2001:db8::1]/path",
            "https://example.com/@michael?email=a@b.com#ref@1",
            "https://en.wikipedia.org/wiki/O'Reilly",
        ] {
            assert_eq!(validate_action_url(good), Ok(good.to_string()), "{good}");
        }

        // Exact 2048-byte URL accepted; 2049-byte rejected.
        let prefix = "https://example.com/";
        let exact = format!(
            "{prefix}{}",
            "a".repeat(MAX_ACTION_URL_BYTES - prefix.len())
        );
        assert_eq!(exact.len(), MAX_ACTION_URL_BYTES);
        assert!(validate_action_url(&exact).is_ok());
        let too_long = format!("{exact}b");
        assert_eq!(too_long.len(), MAX_ACTION_URL_BYTES + 1);
        assert!(validate_action_url(&too_long).is_err());

        // Rejected schemes, injections, malformed hosts/ports, control/whitespace/non-ASCII chars.
        for bad in [
            "",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<script>",
            "ftp://example.com/file",
            "mailto:user@example.com",
            "ssh://example.com",
            "HTTPS://example.com",
            "HTTP://example.com",
            "-https://example.com",
            "--help",
            "https://",
            "https:///etc/passwd",
            "https://?x=1",
            "https://#frag",
            "https://user@example.com",
            "https://user:pass@example.com?x=1",
            "https://evil.com\\@trusted.com",
            "https://\\example.com",
            "http://example.com:+80/",
            "http://example.com:0/",
            "http://example.com:080/",
            "http://example.com:99999/",
            "http://example.com:abc/",
            "http://example.com:/",
            "http://example.com:80:81/",
            "http://[::1/",
            "http://[::1]foo/",
            "http://[]/",
            "http://[::1%25eth0]/",
            "https://.example.com/",
            "https://example..com/",
            "https://-bad.example.com/",
            "https://example.com/a b",
            "https://example.com/a\nb",
            "https://example.com/a\rb",
            "https://example.com/a\tb",
            "https://example.com/a\0b",
            "https://example.com/\x7f",
            "https://example.com/\u{0085}",
            "https://example.com/\u{202e}spoof",
            "https://example.com/café",
            "https://example.com/a<script>",
            "https://example.com/\"quote\"",
            "https://example.com/`cmd`",
            "https://example.com/[raw]",
        ] {
            assert!(validate_action_url(bad).is_err(), "must reject {bad:?}");
        }
    }

    #[test]
    fn invoke_token_and_id_validation_and_ndjson_escaping() {
        assert!(validate_invoke_token("focus-9").is_ok());
        assert!(validate_invoke_token("thread:abc/123 \"q\" \\s").is_ok());

        // Exact 128-byte ASCII & multi-byte UTF-8 boundary.
        let exact_ascii = "t".repeat(MAX_INVOKE_TOKEN_BYTES);
        assert!(validate_invoke_token(&exact_ascii).is_ok());
        assert!(validate_invoke_token(&format!("{exact_ascii}x")).is_err());

        // 32 × 4-byte emoji = 128 bytes ok; 32 × 4 + 1 = 129 bytes err.
        let exact_utf8 = "🔥".repeat(32);
        assert_eq!(exact_utf8.len(), 128);
        assert!(validate_invoke_token(&exact_utf8).is_ok());
        assert!(validate_invoke_token(&format!("{exact_utf8}a")).is_err());

        for bad in [
            "",
            "   ",
            "\t",
            "a\nb",
            "a\rb",
            "a\0b",
            "a\x1bb",
            "a\u{202e}b",
            "a\u{200b}b",
        ] {
            assert!(validate_invoke_token(bad).is_err(), "token {bad:?}");
            assert!(!valid_id(bad), "id {bad:?}");
        }

        // Control chars in Activity.id are rejected.
        assert_eq!(
            parse_line(r#"{"type":"activity","id":"a\nb","title":"ok"}"#),
            None
        );
        assert_eq!(
            parse_line(r#"{"type":"activity","id":"   ","title":"ok"}"#),
            None
        );

        // InvokeEvent escapes quotes and backslashes cleanly as a single NDJSON line.
        let wire = serde_json::to_string(&InvokeEvent::new(r#"id"1"#, r#"tok\n"2"#, 17)).unwrap();
        assert!(!wire.contains('\n') && !wire.contains('\r'));
        let parsed: serde_json::Value = serde_json::from_str(&wire).unwrap();
        assert_eq!(parsed["type"], "invoke");
        assert_eq!(parsed["id"], r#"id"1"#);
        assert_eq!(parsed["token"], r#"tok\n"2"#);
        assert_eq!(parsed["seq"], 17);
    }

    #[test]
    fn sanitize_status_line_strips_ansi_osc_bidi_and_truncates_utf8_cleanly() {
        assert_eq!(
            sanitize_status_line("\x1b[31;1merror\x1b[0m: \x1b]0;title\x07boom", 160),
            "error: boom"
        );
        assert_eq!(
            sanitize_status_line("\x1b]8;;https://evil\x1b\\link\x1b]8;;\x1b\\", 160),
            "link"
        );
        assert_eq!(sanitize_status_line("\u{009B}31mred\u{009B}0m", 160), "red");
        assert_eq!(
            sanitize_status_line("safe\u{202E}txt\u{200B}\u{FEFF}\x1b", 160),
            "safetxt"
        );
        // ANSI-only / whitespace-only collapses to empty string so it doesn't clobber status.
        assert_eq!(sanitize_status_line("\x1b[32m   \t\n\x1b[0m", 160), "");
        // Multi-byte UTF-8 truncation respects char boundaries.
        let truncated = sanitize_status_line("éééééé", 4);
        assert_eq!(truncated, "ééé…");
        assert_eq!(truncated.chars().count(), 4);

        // Protocol Log messages also strip ANSI before control replacement.
        let Some(Message::Log { message, .. }) =
            parse_line(r#"{"type":"log","level":"warn","message":"\u001b[31mwarn\u001b[0m"}"#)
        else {
            panic!("expected log");
        };
        assert_eq!(message, "warn");
    }

    #[test]
    fn text_is_bounded_and_control_free() {
        let long = "x".repeat(500);
        let line = format!(
            r#"{{"type":"activity","id":"a","icon":"abcdefgh","title":"{long}","detail":"one\ntwo","priority":250}}"#
        );
        let Some(Message::Upsert(a)) = parse_line(&line) else {
            panic!("expected activity");
        };
        assert_eq!(a.title.chars().count(), MAX_TITLE);
        assert!(a.title.ends_with('…'));
        assert_eq!(a.icon.chars().count(), MAX_ICON);
        assert_eq!(a.detail, "one two");
        assert_eq!(a.priority, 100);
    }

    #[test]
    fn junk_is_ignored() {
        for line in [
            "",
            "not json",
            r#"{"type":"exec","cmd":"rm"}"#,
            r#"{"type":"activity","id":"","title":"x"}"#,
            r#"{"type":"activity","id":"a","title":"   "}"#,
        ] {
            assert_eq!(parse_line(line), None, "{line:?}");
        }
        let huge = format!(
            r#"{{"type":"activity","id":"a","title":"{}"}}"#,
            "x".repeat(MAX_LINE_BYTES)
        );
        assert_eq!(parse_line(&huge), None);
    }

    #[test]
    fn clear_one_or_all() {
        assert_eq!(
            parse_line(r#"{"type":"clear","id":"a"}"#),
            Some(Message::Clear(Some("a".into())))
        );
        assert_eq!(
            parse_line(r#"{"type":"clear"}"#),
            Some(Message::Clear(None))
        );
    }

    #[test]
    fn elapsed_labels_stay_short() {
        assert_eq!(elapsed_label(100, 142), "42s");
        assert_eq!(elapsed_label(0, 12 * 60 + 5), "12m");
        assert_eq!(elapsed_label(0, 3600 + 4 * 60), "1h04m");
        assert_eq!(elapsed_label(0, 3 * 86_400 + 5), "3d");
        assert_eq!(elapsed_label(500, 100), "0s");
    }

    #[test]
    fn home_widget_protocol_validates_bounds_markup_slot_isolation_and_actions() {
        use manifest::Slot;

        // Valid API 2 home-widget payload with defaults, priority clamp, and mixed actions.
        let valid_line = r#"{"type":"widget","title":"System","priority":250,"rows":[{"key":"CPU","value":"18%"},{"key":"Deploy","value":"green","action":{"kind":"url","url":"https://github.com/michaelmonetized/naarchy"}},{"key":"Sync","value":"idle","action":{"kind":"invoke","token":"sync-now"}},{"key":"BadAct","value":"ok","action":{"kind":"exec","cmd":"sh"}}]}"#;
        let Some(Message::UpsertWidget(w)) =
            parse_line_for(valid_line, manifest::API_V2, Slot::HomeWidget)
        else {
            panic!("expected valid home widget");
        };
        assert_eq!(w.id, DEFAULT_WIDGET_ID);
        assert_eq!(w.title, "System");
        assert_eq!(w.priority, 100);
        assert_eq!(w.rows.len(), 4);
        assert_eq!(w.rows[0].action, None);
        assert_eq!(
            w.rows[1].action,
            Some(Action::Url(
                "https://github.com/michaelmonetized/naarchy".into()
            ))
        );
        assert_eq!(
            w.rows[2].action,
            Some(Action::Invoke {
                token: "sync-now".into()
            })
        );
        // Invalid row action degrades safely to None without dropping valid row.
        assert_eq!(w.rows[3].action, None);

        // Slot isolation: live-activity ignores widget; home-widget ignores activity; api = 1 rejects widget.
        assert_eq!(
            parse_line_for(valid_line, manifest::API_V2, Slot::LiveActivity),
            None
        );
        assert_eq!(
            parse_line_for(valid_line, manifest::API_V1, Slot::HomeWidget),
            None
        );
        assert_eq!(
            parse_line_for(
                r#"{"type":"activity","id":"a","title":"nope"}"#,
                manifest::API_V2,
                Slot::HomeWidget
            ),
            None
        );

        // Clear (with/without id) and Log remain accepted under home-widget.
        assert_eq!(
            parse_line_for(r#"{"type":"clear"}"#, manifest::API_V2, Slot::HomeWidget),
            Some(Message::Clear(None))
        );
        assert_eq!(
            parse_line_for(
                r#"{"type":"clear","id":"sys"}"#,
                manifest::API_V2,
                Slot::HomeWidget
            ),
            Some(Message::Clear(Some("sys".into())))
        );
        assert!(matches!(
            parse_line_for(
                r#"{"type":"log","level":"warn","message":"retrying"}"#,
                manifest::API_V2,
                Slot::HomeWidget
            ),
            Some(Message::Log {
                level: log::Level::Warn,
                ..
            })
        ));

        // Explicit valid id preserved; explicit invalid id fails closed (no silent fallback).
        let Some(Message::UpsertWidget(with_id)) = parse_line_for(
            r#"{"type":"widget","id":"sys-1","icon":"abcdefgh","title":"Sys","rows":[{"key":"k","value":"v"}]}"#,
            manifest::API_V2,
            Slot::HomeWidget,
        ) else {
            panic!("expected widget with custom id");
        };
        assert_eq!(with_id.id, "sys-1");
        assert_eq!(with_id.icon.chars().count(), MAX_ICON);
        assert_eq!(with_id.priority, 40);
        for bad_id in ["", "   ", "bad\nid", "bad\u{202e}id"] {
            let line = serde_json::json!({
                "type": "widget",
                "id": bad_id,
                "title": "Sys",
                "rows": [{"key": "k", "value": "v"}]
            })
            .to_string();
            assert_eq!(
                parse_line_for(&line, manifest::API_V2, Slot::HomeWidget),
                None,
                "must fail closed for explicit invalid id {bad_id:?}"
            );
        }

        // Row bounds: 0 rows and > MAX_WIDGET_ROWS fail closed; exact MAX_WIDGET_ROWS passes.
        assert_eq!(
            parse_line_for(
                r#"{"type":"widget","title":"Empty","rows":[]}"#,
                manifest::API_V2,
                Slot::HomeWidget
            ),
            None
        );
        let rows_exact: Vec<_> = (0..MAX_WIDGET_ROWS)
            .map(|i| serde_json::json!({"key": format!("k{i}"), "value": format!("v{i}")}))
            .collect();
        let line_exact =
            serde_json::json!({"type": "widget", "title": "Exact", "rows": rows_exact}).to_string();
        assert!(parse_line_for(&line_exact, manifest::API_V2, Slot::HomeWidget).is_some());

        let rows_over: Vec<_> = (0..=MAX_WIDGET_ROWS)
            .map(|i| serde_json::json!({"key": format!("k{i}"), "value": format!("v{i}")}))
            .collect();
        let line_over =
            serde_json::json!({"type": "widget", "title": "Over", "rows": rows_over}).to_string();
        assert_eq!(
            parse_line_for(&line_over, manifest::API_V2, Slot::HomeWidget),
            None
        );

        // Unknown fields on widget or rows (css/markup/html/color) fail closed via deny_unknown_fields.
        for bad_extra in [
            r#"{"type":"widget","title":"Sys","css":"*{color:red}","rows":[{"key":"k","value":"v"}]}"#,
            r#"{"type":"widget","title":"Sys","markup":true,"rows":[{"key":"k","value":"v"}]}"#,
            r#"{"type":"widget","title":"Sys","rows":[{"key":"k","value":"v","html":"<b>1</b>"}]}"#,
            r##"{"type":"widget","title":"Sys","rows":[{"key":"k","value":"v","color":"#ff0000"}]}"##,
        ] {
            assert_eq!(
                parse_line_for(bad_extra, manifest::API_V2, Slot::HomeWidget),
                None,
                "must reject unknown field: {bad_extra}"
            );
        }

        // Line > MAX_LINE_BYTES fails closed.
        let huge = format!(
            r#"{{"type":"widget","title":"Sys","rows":[{{"key":"k","value":"{}"}}]}}"#,
            "x".repeat(MAX_LINE_BYTES)
        );
        assert_eq!(
            parse_line_for(&huge, manifest::API_V2, Slot::HomeWidget),
            None
        );
    }

    #[test]
    fn home_widget_markup_and_control_sanitization_and_utf8_bounds() {
        use manifest::Slot;

        // Pango/HTML tags (including quoted `>`, slash-attrs, comments, PIs, nested tags) are stripped,
        // ANSI/bidi/controls are stripped, entities stay literal, and safe non-tag `<` literals survive.
        let payload = serde_json::json!({
            "type": "widget",
            "title": "\x1b[31m<b>System</b>\x1b[0m <!--hidden--> <?xml x?>",
            "rows": [
                {"key": "<span title=\"a > b\" foreground='red'>CPU</span>", "value": "<b/style=\"color:red\">18%</b> &lt;ok&gt;"},
                {"key": "Latency", "value": "< 5ms · x <= 10 · <3"},
                {"key": "Nested", "value": "<sc<script>ript>safe</script>"},
                {"key": "Unclosed", "value": "<span color='red' stays literal\u{202E}"},
                {"key": "é".repeat(50), "value": "🚀".repeat(120)}
            ]
        })
        .to_string();
        let Some(Message::UpsertWidget(w)) =
            parse_line_for(&payload, manifest::API_V2, Slot::HomeWidget)
        else {
            panic!("expected sanitized widget");
        };
        assert_eq!(w.title, "System");
        assert_eq!(w.rows[0].key, "CPU");
        assert_eq!(w.rows[0].value, "18% &lt;ok&gt;");
        assert_eq!(w.rows[1].value, "< 5ms · x <= 10 · <3");
        assert_eq!(w.rows[2].value, "safe");
        assert_eq!(w.rows[3].value, "<span color='red' stays literal");
        assert_eq!(w.rows[4].key.chars().count(), MAX_WIDGET_KEY);
        assert!(w.rows[4].key.ends_with('…'));
        assert_eq!(w.rows[4].value.chars().count(), MAX_WIDGET_VALUE);
        assert!(w.rows[4].value.ends_with('…'));

        // Markup-only title/key/value becomes empty and fails closed.
        for empty_case in [
            r#"{"type":"widget","title":"<b>  </b>","rows":[{"key":"k","value":"v"}]}"#,
            r#"{"type":"widget","title":"Ok","rows":[{"key":"<i></i>","value":"v"}]}"#,
            r#"{"type":"widget","title":"Ok","rows":[{"key":"k","value":"<img src=x onerror=alert(1)>"}]}"#,
        ] {
            assert_eq!(
                parse_line_for(empty_case, manifest::API_V2, Slot::HomeWidget),
                None,
                "must reject markup-only empty field: {empty_case}"
            );
        }

        // Adversarial deeply nested tags (> MAX_TAG_STRIP_PASSES) fail closed in bounded time.
        let deep_nest = format!("{}x{}", "<a".repeat(20), ">".repeat(20));
        assert_eq!(strip_markup_tags_bounded(&deep_nest), None);
        // Repeated unclosed quotes (no `>`) finish instantly and stay literal.
        let unclosed_quotes = "<a \"".repeat(2000);
        assert_eq!(
            strip_markup_tags_bounded(&unclosed_quotes).as_deref(),
            Some(unclosed_quotes.as_str())
        );

        // URL display host helper extracts host[:port] cleanly.
        assert_eq!(
            url_display_host("https://github.com/michaelmonetized/naarchy").as_deref(),
            Some("github.com")
        );
        assert_eq!(
            url_display_host("http://127.0.0.1:3773/thread/1").as_deref(),
            Some("127.0.0.1:3773")
        );
        assert_eq!(url_display_host("file:///etc/passwd"), None);
    }
}
