//! Calendar: fetch iCloud/Google ICS feeds, cache them, and parse today's
//! meetings (filtering out noise like birthdays/anniversaries/holidays).

use super::encode_uri_component;
use crate::timefmt;
use gtk4::glib::{DateTime, TimeZone};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::services::{Event, EventTx};

#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct CalEvent {
    pub summary: String,
    pub location: String,
    pub all_day: bool,
    /// Local wall-clock as "HH:MM"; empty for all-day.
    pub time_str: String,
    /// Approx. absolute start (epoch) for ordering + "next" detection.
    pub start_epoch: u64,
    /// Approx. absolute end (epoch). Used to drop finished meetings on cache hits.
    pub end_epoch: u64,
    /// Virtual meeting join URL (Meet/Zoom/Teams) extracted from DESCRIPTION/LOCATION/URL
    pub join_url: Option<String>,
    /// Human label for join_url: "Meet" | "Zoom" | "Teams"
    pub join_kind: Option<String>,
    /// Driving directions URL for physical addresses (Google Maps)
    pub directions_url: Option<String>,
    /// "Leave 09:23 (18 min)" computed from current location — filled async
    pub leave_label: Option<String>,
}

fn cache_dir() -> PathBuf {
    crate::util::cache_dir().join("calendar")
}

const FEED_LIMIT: usize = 8 * 1024 * 1024;
const MAX_CACHED_FEEDS: usize = 64;
const MAX_CACHED_EVENTS: usize = 2048;
const RACY_COARSE_MARGIN_NS: i128 = 1_000_000_000;
const RACY_FINE_MARGIN_NS: i128 = 50_000_000;

fn feed_path(url: &str) -> PathBuf {
    cache_dir().join(format!("{}.ics", crate::util::cache_key(url.as_bytes())))
}

/// Download with bounded parallelism; publish complete feeds with atomic rename.
pub async fn refresh_feeds(feeds: &[String]) {
    for group in feeds.chunks(4) {
        let mut tasks = tokio::task::JoinSet::new();
        for url in group {
            let url = url.clone();
            tasks.spawn_blocking(move || {
                let path = feed_path(&url);
                let Some(body) = fetch(&url) else {
                    // Calendar URLs often contain private feed tokens. Never log them.
                    log::warn!("calendar: feed refresh failed; keeping last cached copy");
                    return;
                };
                if let Err(err) = crate::util::atomic_write_private(&path, body.as_bytes()) {
                    // Never log feed URL (may contain private tokens).
                    log::warn!("calendar: failed to save cached feed: {err}");
                }
            });
        }
        while tasks.join_next().await.is_some() {}
    }
}

fn fetch(url: &str) -> Option<String> {
    let url = url
        .strip_prefix("webcal://")
        .map(|u| format!("https://{u}"))
        .unwrap_or_else(|| url.to_string());
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return None;
    }
    let resp = ureq::get(&url)
        .timeout(Duration::from_secs(15))
        .call()
        .ok()?;
    let bytes = super::read_limited(resp.into_reader(), FEED_LIMIT).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let text = text.trim_start_matches('\u{feff}').trim_start();
    (text.starts_with("BEGIN:VCALENDAR") && text.trim_end().ends_with("END:VCALENDAR"))
        .then(|| text.to_string())
}

/// Background service: refresh feeds every `refresh_min`, then emit
/// `Event::CalendarReload` so the UI re-renders.
pub async fn run(tx: EventTx, feeds: Vec<String>, refresh_min: u64) {
    // Remove caches for calendars no longer configured, including old index-based names.
    // Otherwise deleting/reordering a feed could keep showing its private events forever.
    let keep: std::collections::HashSet<_> = feeds.iter().map(|url| feed_path(url)).collect();
    if let Ok(entries) = std::fs::read_dir(cache_dir()) {
        for path in entries.filter_map(Result::ok).map(|e| e.path()) {
            if path.extension().is_some_and(|ext| ext == "ics") && !keep.contains(&path) {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    invalidate_today_cache();
    if feeds.is_empty() {
        return;
    }
    tx.send(Event::CalendarReload);
    loop {
        refresh_feeds(&feeds).await;
        tx.send(Event::CalendarReload);
        for _ in 0..refresh_min.clamp(1, 1440) {
            tokio::time::sleep(Duration::from_secs(60)).await;
            // Re-evaluate local dates and expired meetings without another download.
            tx.send(Event::CalendarReload);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FeedStamp {
    path: PathBuf,
    dev: u64,
    ino: u64,
    len: u64,
    mtime_sec: i64,
    mtime_nsec: i64,
    ctime_sec: i64,
    ctime_nsec: i64,
}

impl FeedStamp {
    fn from_meta(path: &Path, meta: &std::fs::Metadata) -> Self {
        Self {
            path: path.to_path_buf(),
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
            mtime_sec: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            ctime_sec: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        }
    }

    fn timestamp_racy(sec: i64, nsec: i64, wall_now_ns: i128) -> bool {
        let ts_ns = (sec as i128)
            .saturating_mul(1_000_000_000)
            .saturating_add(nsec as i128);
        if ts_ns > wall_now_ns {
            return true;
        }
        let margin = if nsec == 0 {
            RACY_COARSE_MARGIN_NS
        } else {
            RACY_FINE_MARGIN_NS
        };
        wall_now_ns < ts_ns.saturating_add(margin)
    }

    fn is_racy_at(&self, wall_now_ns: i128) -> bool {
        Self::timestamp_racy(self.mtime_sec, self.mtime_nsec, wall_now_ns)
            || Self::timestamp_racy(self.ctime_sec, self.ctime_nsec, wall_now_ns)
    }
}

struct TodayCache {
    dir: PathBuf,
    day_bounds: (i64, i64),
    parsed_at_epoch: i64,
    populated_at_ns: i128,
    stamps: Vec<FeedStamp>,
    events: Vec<CalEvent>,
}

static TODAY_CACHE: Mutex<Option<TodayCache>> = Mutex::new(None);

fn lock_today_cache(
    cache: &Mutex<Option<TodayCache>>,
) -> std::sync::MutexGuard<'_, Option<TodayCache>> {
    match cache.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            *guard = None;
            cache.clear_poison();
            guard
        }
    }
}

fn invalidate_today_cache() {
    let mut guard = lock_today_cache(&TODAY_CACHE);
    *guard = None;
}

fn system_now_snapshot() -> (i64, i128) {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(dur) => {
            let secs = dur.as_secs().min(i64::MAX as u64) as i64;
            let nanos = (secs as i128)
                .saturating_mul(1_000_000_000)
                .saturating_add(dur.subsec_nanos() as i128);
            (secs, nanos)
        }
        Err(err) => {
            let dur = err.duration();
            let secs = -((dur.as_secs().min(i64::MAX as u64)) as i64);
            let nanos = -((dur.as_secs() as i128)
                .saturating_mul(1_000_000_000)
                .saturating_add(dur.subsec_nanos() as i128));
            (secs, nanos)
        }
    }
}

fn local_day_bounds(now: i64) -> Option<(i64, i64)> {
    let today = DateTime::from_unix_local(now).ok()?;
    let midnight =
        DateTime::from_local(today.year(), today.month(), today.day_of_month(), 0, 0, 0.0).ok()?;
    let tomorrow = midnight.add_days(1).ok()?;
    Some((midnight.to_unix(), tomorrow.to_unix()))
}

struct ProbedFeeds {
    stamps: Vec<FeedStamp>,
    complete: bool,
}

fn probe_cached_ics(dir: &Path) -> ProbedFeeds {
    let entries = match std::fs::read_dir(dir) {
        Ok(d) => d,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return ProbedFeeds {
                stamps: Vec::new(),
                complete: true,
            };
        }
        Err(_) => {
            return ProbedFeeds {
                stamps: Vec::new(),
                complete: false,
            };
        }
    };
    let mut paths = Vec::new();
    let mut complete = true;
    for entry in entries {
        match entry {
            Ok(e) => {
                let p = e.path();
                if p.extension().is_some_and(|ext| ext == "ics") {
                    paths.push(p);
                }
            }
            Err(_) => {
                complete = false;
            }
        }
    }
    paths.sort();

    let mut stamps = Vec::with_capacity(paths.len());
    for path in paths {
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                if !meta.file_type().is_file() {
                    log::debug!("calendar: skipping non-regular cache entry");
                    continue;
                }
                stamps.push(FeedStamp::from_meta(&path, &meta));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                complete = false;
            }
            Err(_) => {
                complete = false;
            }
        }
    }
    ProbedFeeds { stamps, complete }
}

fn event_expired(event: &CalEvent, now: u64) -> bool {
    !event.all_day && event.start_epoch < now.saturating_sub(3600) && event.end_epoch <= now
}

fn visible_events_at(events: &[CalEvent], now: i64) -> Vec<CalEvent> {
    let now_u64 = now.max(0) as u64;
    events
        .iter()
        .filter(|event| !event_expired(event, now_u64))
        .cloned()
        .collect()
}

/// Read every cached feed and return today's meetings, newest source last wins.
///
/// Reuses the last parse when the local day bounds and ICS file stamps are
/// unchanged and settled, so the 60-second calendar tick does not re-read
/// multi-megabyte feeds. Expired meetings are still dropped on cache hits.
pub fn today_from_cache() -> Vec<CalEvent> {
    let (now_epoch, wall_now_ns) = system_now_snapshot();
    let dir = cache_dir();
    let Some(day_bounds) = local_day_bounds(now_epoch) else {
        invalidate_today_cache();
        return Vec::new();
    };
    let mut parse_count = 0usize;
    today_from_cache_in(
        &dir,
        now_epoch,
        wall_now_ns,
        day_bounds,
        &TODAY_CACHE,
        &mut parse_count,
    )
}

fn today_from_cache_in(
    dir: &Path,
    now_epoch: i64,
    wall_now_ns: i128,
    day_bounds: (i64, i64),
    cache: &Mutex<Option<TodayCache>>,
    parse_count: &mut usize,
) -> Vec<CalEvent> {
    let probed = probe_cached_ics(dir);
    if probed.stamps.is_empty() {
        let mut guard = lock_today_cache(cache);
        *guard = None;
        return Vec::new();
    }

    if probed.complete {
        let guard = lock_today_cache(cache);
        if let Some(entry) = guard.as_ref() {
            if entry.dir == dir
                && entry.day_bounds == day_bounds
                && now_epoch >= entry.parsed_at_epoch
                && wall_now_ns >= entry.populated_at_ns
                && entry.stamps == probed.stamps
            {
                return visible_events_at(&entry.events, now_epoch);
            }
        }
    }

    let mut out = Vec::new();
    let mut read_stamps = Vec::with_capacity(probed.stamps.len());
    let mut cacheable = probed.complete && probed.stamps.len() <= MAX_CACHED_FEEDS;
    for probe_stamp in &probed.stamps {
        let Ok((bytes, fd_meta)) =
            crate::util::read_file_limited_with_meta(&probe_stamp.path, FEED_LIMIT, false)
        else {
            log::debug!("calendar: skipping unreadable cached feed");
            cacheable = false;
            continue;
        };
        if bytes.len() as u64 != fd_meta.len() {
            // File size changed mid-read (in-place truncate/append); skip torn bytes.
            cacheable = false;
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            log::debug!("calendar: skipping non-UTF-8 cached feed");
            cacheable = false;
            continue;
        };
        let fd_stamp = FeedStamp::from_meta(&probe_stamp.path, &fd_meta);
        let post_matches = std::fs::symlink_metadata(&probe_stamp.path)
            .ok()
            .is_some_and(|post_meta| {
                post_meta.file_type().is_file()
                    && FeedStamp::from_meta(&probe_stamp.path, &post_meta) == fd_stamp
            });
        if fd_stamp != *probe_stamp || !post_matches || fd_stamp.is_racy_at(wall_now_ns) {
            cacheable = false;
        }
        *parse_count += 1;
        out.extend(parse_ics_at_bounds(&text, now_epoch, day_bounds));
        read_stamps.push(fd_stamp);
    }
    out.sort_by_key(|e| e.start_epoch);

    {
        let mut guard = lock_today_cache(cache);
        if cacheable
            && !read_stamps.is_empty()
            && read_stamps.len() <= MAX_CACHED_FEEDS
            && out.len() <= MAX_CACHED_EVENTS
        {
            *guard = Some(TodayCache {
                dir: dir.to_path_buf(),
                day_bounds,
                parsed_at_epoch: now_epoch,
                populated_at_ns: wall_now_ns,
                stamps: read_stamps,
                events: out.clone(),
            });
        } else {
            *guard = None;
        }
    }
    visible_events_at(&out, now_epoch)
}

/// Enrich physical-location events with "Leave HH:MM (N min)" via current location.
/// Blocking — call from a background thread after travel estimates are enabled.
pub fn enrich_with_travel(mut events: Vec<CalEvent>) -> Vec<CalEvent> {
    if !events
        .iter()
        .any(|ev| ev.directions_url.is_some() && !ev.all_day)
    {
        return events;
    }
    let Some(cur) = crate::services::location::current_coords() else {
        return events;
    };
    for ev in events.iter_mut() {
        if ev.all_day || ev.directions_url.is_none() || ev.location.is_empty() {
            continue;
        }
        // avoid hammering Nominatim/OSRM for far-future events (only today, already filtered)
        if let Some(dest) = crate::services::location::geocode(&ev.location) {
            if let Some(label) =
                crate::services::location::leave_label_for(ev.start_epoch, cur, dest)
            {
                ev.leave_label = Some(label);
            }
        }
    }
    events
}

/// Parse an ICS calendar and keep only events on the local "today" (skipping
/// birthdays / anniversaries — Google emits those with the BIRTHDAY category,
/// iCloud titles them "...'s Birthday").
#[cfg(test)]
pub fn parse_ics(text: &str) -> Vec<CalEvent> {
    parse_ics_at(text, timefmt::now_epoch() as i64)
}

type Properties = HashMap<String, String>;

struct CalendarRecord {
    props: Properties,
    recurrence: String,
    uid: String,
    recurrence_id: Option<i64>,
}

fn cancelled(props: &Properties) -> bool {
    props
        .get("STATUS")
        .is_some_and(|v| v.eq_ignore_ascii_case("CANCELLED"))
}

fn revision(props: &Properties) -> (u64, &str) {
    (
        props
            .get("SEQUENCE")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0),
        props
            .get("LAST-MODIFIED")
            .or_else(|| props.get("DTSTAMP"))
            .map(String::as_str)
            .unwrap_or_default(),
    )
}

#[cfg(test)]
fn parse_ics_at(text: &str, now: i64) -> Vec<CalEvent> {
    let Some(day_bounds) = local_day_bounds(now) else {
        return vec![];
    };
    parse_ics_at_bounds(text, now, day_bounds)
}

fn parse_ics_at_bounds(text: &str, now: i64, (begin, end): (i64, i64)) -> Vec<CalEvent> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut records: BTreeMap<(String, Option<i64>), CalendarRecord> = BTreeMap::new();
    for (index, block) in block_split(text, "BEGIN:VEVENT", "END:VEVENT")
        .into_iter()
        .take(10_000)
        .enumerate()
    {
        let props = ics_props(&block);
        let uid = props
            .get("UID")
            .cloned()
            .unwrap_or_else(|| format!("anonymous-{index}"));
        let recurrence_id = event_datetime(&props, "RECURRENCE-ID").map(|(date, _)| date.to_unix());
        let recurrence = unfold_ics(&block)
            .lines()
            .filter(|line| {
                matches!(
                    line.split([';', ':'])
                        .next()
                        .unwrap_or_default()
                        .to_uppercase()
                        .as_str(),
                    "DTSTART" | "RRULE" | "RDATE" | "EXDATE"
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let key = (uid.clone(), recurrence_id);
        if records
            .get(&key)
            .is_some_and(|old| revision(&old.props) > revision(&props))
        {
            continue;
        }
        records.insert(
            key,
            CalendarRecord {
                props,
                recurrence,
                uid,
                recurrence_id,
            },
        );
    }
    let replaced: HashSet<_> = records
        .values()
        .filter_map(|r| r.recurrence_id.map(|id| (r.uid.as_str(), id)))
        .collect();
    let cancelled_series: HashSet<_> = records
        .values()
        .filter(|r| r.recurrence_id.is_none() && cancelled(&r.props))
        .map(|r| r.uid.as_str())
        .collect();
    let mut events = Vec::new();
    for record in records.values() {
        if Instant::now() >= deadline {
            log::warn!("calendar: recurrence expansion reached processing limit");
            break;
        }
        if cancelled(&record.props) || cancelled_series.contains(record.uid.as_str()) {
            continue;
        }
        // Detached instances inherit unchanged details from their recurring master.
        let mut props = if record.recurrence_id.is_some() {
            records
                .get(&(record.uid.clone(), None))
                .map(|r| r.props.clone())
                .unwrap_or_default()
        } else {
            Properties::new()
        };
        props.extend(record.props.clone());
        let Some((start, all_day)) = event_start(&props) else {
            continue;
        };
        let recurring = record.recurrence_id.is_none()
            && (props.contains_key("RRULE") || props.contains_key("RDATE"));
        let starts = if recurring {
            recurrence_dates(&record.recurrence, begin, end, deadline)
        } else {
            vec![start.to_unix()]
        };
        for start in starts {
            if record.recurrence_id.is_none() && replaced.contains(&(record.uid.as_str(), start)) {
                continue;
            }
            if let Some(event) = event_for_occurrence(&props, start, all_day, begin, end, now) {
                events.push(event);
            }
        }
    }
    events.sort_by_key(|e| e.start_epoch);
    events
}

/// The iterator's internal limit plus outer count/time limits bound hostile or
/// accidentally huge recurrences, including infinitely repeating rules.
fn recurrence_dates(text: &str, begin: i64, end: i64, deadline: Instant) -> Vec<i64> {
    let Ok(set) = text.parse::<rrule::RRuleSet>() else {
        log::debug!("calendar: invalid recurrence set skipped");
        return vec![];
    };
    let start = *set.get_dt_start();
    let set = set.rdate(start).limit();
    let mut dates = Vec::new();
    for (index, date) in set.into_iter().take(100_000).enumerate() {
        if index % 64 == 0 && Instant::now() >= deadline {
            break;
        }
        let epoch = date.timestamp();
        if epoch >= end {
            break;
        }
        if epoch >= begin {
            if dates.last() != Some(&epoch) {
                dates.push(epoch);
            }
            if dates.len() >= 256 {
                break;
            }
        }
    }
    dates
}

fn event_for_occurrence(
    props: &Properties,
    start: i64,
    all_day: bool,
    begin: i64,
    end: i64,
    now: i64,
) -> Option<CalEvent> {
    let summary = props
        .get("SUMMARY")
        .map(String::as_str)
        .unwrap_or("(untitled)")
        .trim();
    let category = props
        .get("CATEGORIES")
        .map(|v| v.to_uppercase())
        .unwrap_or_default();
    if category.contains("BIRTHDAY") || category.contains("ANNIVERSARY") {
        return None;
    }
    let title = summary.to_lowercase();
    if title.contains("birthday") || title.contains("anniversary") || title.contains("holiday") {
        return None;
    }
    let original_start = event_start(props)?.0.to_unix();
    let duration = event_datetime(props, "DTEND")
        .map(|(date, _)| (date.to_unix() - original_start).max(0))
        .unwrap_or(0);
    let finish = start.saturating_add(duration);
    if start >= end || (start < begin && finish <= begin) {
        return None;
    }
    if !all_day && start < now.saturating_sub(3600) && finish <= now {
        return None;
    }
    let local = DateTime::from_unix_local(start).ok()?;
    let location = props
        .get("LOCATION")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let (join_url, join_kind) = extract_join_url(props);
    let directions_url = is_physical_address(&location).then(|| directions_url_for(&location));
    Some(CalEvent {
        summary: summary.to_string(),
        location,
        all_day,
        time_str: if all_day {
            "All day".into()
        } else {
            format!("{:02}:{:02}", local.hour(), local.minute())
        },
        start_epoch: start.max(0) as u64,
        end_epoch: finish.max(0) as u64,
        join_url,
        join_kind,
        directions_url,
        leave_label: None,
    })
}

/// Resolve TZID/UTC/floating dates with GLib's timezone database, including DST.
fn event_start(props: &std::collections::HashMap<String, String>) -> Option<(DateTime, bool)> {
    event_datetime(props, "DTSTART")
}

fn event_datetime(props: &Properties, property: &str) -> Option<(DateTime, bool)> {
    let (year, month, day, (hour, minute), utc, all_day) = parse_dtstart(props.get(property)?)?;
    let timezone = if utc {
        TimeZone::utc()
    } else if let Some(tzid) = props.get(&format!("{property};TZID")) {
        {
            let id = tzid.trim_matches('"');
            let zone = TimeZone::new(Some(id));
            if zone.identifier().as_str() != id {
                return None;
            }
            zone
        }
    } else {
        TimeZone::local()
    };
    let start = DateTime::new(
        &timezone,
        year,
        month as i32,
        day as i32,
        hour as i32,
        minute as i32,
        props
            .get(property)
            .and_then(|v| v.split_once('T'))
            .and_then(|(_, t)| t.get(4..6))
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0)
            .min(59) as f64,
    )
    .ok()?;
    Some((start, all_day))
}

/// Split text on BEGIN/END markers, returning interior content lines.
fn block_split(text: &str, begin: &str, end: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut inside = false;
    for line in text.lines() {
        let l = line.trim_end_matches('\r');
        if l.eq_ignore_ascii_case(begin) {
            inside = true;
            cur.clear();
            continue;
        }
        if l.eq_ignore_ascii_case(end) {
            inside = false;
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if inside {
            cur.push_str(l);
            cur.push('\n');
        }
    }
    out
}

/// Parse folded ICS lines into a map of the LAST value per property name.
fn ics_props(block: &str) -> std::collections::HashMap<String, String> {
    let mut props = std::collections::HashMap::new();
    let unfolded = unfold_ics(block);
    for line in unfolded.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let mut parameters = name.split(';');
        let key = parameters.next().unwrap_or_default().to_uppercase();
        for parameter in parameters {
            if let Some((name, value)) = parameter.split_once('=') {
                if name.eq_ignore_ascii_case("TZID") {
                    props.insert(format!("{key};TZID"), value.to_string());
                }
            }
        }
        props.insert(key, unescape_ics(value));
    }
    props
}

fn unfold_ics(block: &str) -> String {
    let mut unfolded = String::new();
    for line in block.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with(' ') || line.starts_with('\t') {
            // RFC 5545 removes exactly one folding character, preserving content spaces.
            unfolded.push_str(&line[1..]);
        } else {
            unfolded.push('\n');
            unfolded.push_str(line);
        }
    }
    // Alarm components have their own SUMMARY/DTSTART. They must not replace
    // the surrounding event's fields or leak into the recurrence rule set.
    let mut depth = 0_u32;
    unfolded
        .lines()
        .filter(|line| {
            if line.starts_with("BEGIN:") {
                depth += 1;
                return false;
            }
            if line.starts_with("END:") {
                depth = depth.saturating_sub(1);
                return false;
            }
            depth == 0
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn unescape_ics(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(c) => out.push(c),
            None => out.push('\\'),
        }
    }
    out
}

fn extract_join_url(
    props: &std::collections::HashMap<String, String>,
) -> (Option<String>, Option<String>) {
    // scan all prop values for a virtual meeting URL, prefer Meet > Zoom > Teams
    let mut candidates: Vec<(String, String)> = Vec::new();
    for v in props.values() {
        for url in find_urls(v) {
            if let Some(kind) = classify_join_url(&url) {
                candidates.push((url, kind));
            }
        }
    }
    // also check raw block values that might be in X- props with different casing
    if candidates.is_empty() {
        return (None, None);
    }
    // prefer Meet, then Zoom, then Teams
    let order = |k: &str| match k {
        "Meet" => 0,
        "Zoom" => 1,
        "Teams" => 2,
        _ => 3,
    };
    candidates.sort_by_key(|(_, k)| order(k));
    let (url, kind) = candidates.into_iter().next().unwrap();
    (Some(url), Some(kind))
}

fn find_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut rest = text;
    while let Some(start) = [rest.find("https://"), rest.find("http://")]
        .into_iter()
        .flatten()
        .min()
    {
        rest = &rest[start..];
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '>' | '<' | ')' | ']'))
            .unwrap_or(rest.len());
        let url = rest[..end].trim_end_matches(['.', ',', ';', '!']);
        if url.len() > 10 {
            urls.push(url.to_string());
        }
        rest = &rest[end..];
    }
    urls
}

fn classify_join_url(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.contains('@') {
        return None;
    }
    let host = authority.split(':').next()?.to_ascii_lowercase();
    let matches = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
    if host == "meet.google.com" {
        Some("Meet".into())
    } else if matches("zoom.us") || matches("zoom.com") {
        Some("Zoom".into())
    } else if matches("teams.microsoft.com")
        || matches("teams.live.com")
        || matches("teams.cloud.microsoft")
    {
        Some("Teams".into())
    } else {
        None
    }
}

fn is_physical_address(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    let lower = t.to_lowercase();
    // if it looks like a URL, not physical
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return false;
    }
    if classify_join_url(t).is_some() {
        return false;
    }
    // must not be all URL-like, and contain some address heuristics
    // Google Calendar often puts address with commas and numbers
    let has_digit = t.chars().any(|c| c.is_ascii_digit());
    let has_comma = t.contains(',');
    let has_letter = t.chars().any(|c| c.is_alphabetic());
    let len_ok = t.len() > 8;
    // if it has a comma and digit and letter, likely address; or long with comma
    (has_comma || has_digit) && len_ok && has_letter
}

fn directions_url_for(address: &str) -> String {
    // use Google Maps directions with destination; origin defaults to current location
    let enc = encode_uri_component(address);
    format!(
        "https://www.google.com/maps/dir/?api=1&destination={}&travelmode=driving",
        enc
    )
}

/// Returns (y, m, d, (h, m), is_utc, all_day).
#[allow(clippy::type_complexity)]
fn parse_dtstart(s: &str) -> Option<(i32, u32, u32, (u32, u32), bool, bool)> {
    // s may be just "20260831T100000" (from ics_props) or full "DTSTART;TZID=...:20260831T100000"
    let value = s.rsplit(':').next().unwrap_or(s);
    let (date, time) = match value.split_once('T') {
        Some((d, t)) => (d, Some(t)),
        None => (value, None),
    };
    if date.len() != 8 || !date.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let y: i32 = date[0..4].parse().ok()?;
    let m: u32 = date[4..6].parse().ok()?;
    let d: u32 = date[6..8].parse().ok()?;
    if !(1..=9999).contains(&y)
        || !(1..=12).contains(&m)
        || d == 0
        || d > timefmt::days_in_month(y, m)
    {
        return None;
    }
    match time {
        None => Some((y, m, d, (0, 0), false, true)),
        Some(t) => {
            let utc = t.ends_with('Z');
            let t = t.trim_end_matches('Z');
            if !matches!(t.len(), 4 | 6) || !t.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let h: u32 = t.get(0..2)?.parse().ok()?;
            let mi: u32 = t.get(2..4)?.parse().ok()?;
            if h > 23 || mi > 59 || (t.len() == 6 && t[4..6].parse::<u32>().ok()? > 60) {
                return None;
            }
            Some((y, m, d, (h, mi), utc, false))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dtstart_variants() {
        assert_eq!(
            parse_dtstart("DTSTART:20260826T120000Z"),
            Some((2026, 8, 26, (12, 0), true, false))
        );
        assert_eq!(
            parse_dtstart("DTSTART;TZID=America/New_York:20260826T090000"),
            Some((2026, 8, 26, (9, 0), false, false))
        );
        assert_eq!(
            parse_dtstart("DTSTART;VALUE=DATE:20260826"),
            Some((2026, 8, 26, (0, 0), false, true))
        );
    }

    #[test]
    fn unfold_and_blocks() {
        let ics = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nSUMMARY:Morning \r\n standup\nEND:VEVENT\n";
        let props = ics_props(block_split(ics, "BEGIN:VEVENT", "END:VEVENT")[0].as_str());
        assert_eq!(props["SUMMARY"], "Morning standup");
    }

    #[test]
    fn filters_birthdays_by_category() {
        let text = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nSUMMARY:Alex's birthday (30)\nCATEGORIES:BIRTHDAY\nDTSTART;VALUE=DATE:20260827\nEND:VEVENT\nEND:VCALENDAR";
        // Any date regardless — category filter drops it before date handling.
        assert_eq!(parse_ics(text).len(), 0);
    }

    #[test]
    fn rejects_malformed_dates_without_panicking() {
        for value in [
            "éééé",
            "20260230",
            "20261301",
            "20260101T256000",
            "20260101T1200garbage",
        ] {
            assert!(parse_dtstart(value).is_none(), "{value}");
        }
        assert!(parse_dtstart("20240229T123000Z").is_some());
    }

    #[test]
    fn honors_calendar_timezone_and_daylight_saving() {
        let summer = event_start(&ics_props("DTSTART;TZID=America/New_York:20260701T090000"))
            .unwrap()
            .0;
        let winter = event_start(&ics_props("DTSTART;TZID=America/New_York:20260101T090000"))
            .unwrap()
            .0;
        assert_eq!(summer.to_utc().unwrap().hour(), 13);
        assert_eq!(winter.to_utc().unwrap().hour(), 14);
        assert!(event_start(&ics_props("DTSTART;TZID=Invalid/Zone:20260701T090000")).is_none());
    }

    #[test]
    fn unfolds_exactly_one_space_and_decodes_escaped_text() {
        let props =
            ics_props("SUMMARY:Plan\\, review\\; ship\n  today\nDESCRIPTION:Line one\\nLine two");
        assert_eq!(props["SUMMARY"], "Plan, review; ship today");
        assert_eq!(props["DESCRIPTION"], "Line one\nLine two");
    }

    #[test]
    fn meeting_links_require_real_provider_hosts() {
        assert_eq!(
            classify_join_url("https://company.zoom.us/j/123").as_deref(),
            Some("Zoom")
        );
        assert!(classify_join_url("https://zoom.us.attacker.test/j/123").is_none());
        assert!(classify_join_url("https://attacker.test/?url=meet.google.com").is_none());
        assert_eq!(
            find_urls("http://first.test https://meet.google.com/abc。 next").len(),
            2
        );
        assert_eq!(
            find_urls("https://meet.google.com/abc\u{2003}after"),
            vec!["https://meet.google.com/abc"]
        );
    }

    fn epoch(value: &str) -> i64 {
        DateTime::from_iso8601(value, None).unwrap().to_unix()
    }

    #[test]
    fn recurring_meetings_follow_dst_and_excluded_dates() {
        let dates = recurrence_dates(
            "DTSTART;TZID=America/New_York:20261025T090000\nRRULE:FREQ=WEEKLY;COUNT=4\nEXDATE;TZID=America/New_York:20261108T090000",
            epoch("2026-10-25T00:00:00Z"), epoch("2026-11-20T00:00:00Z"),
            Instant::now() + Duration::from_secs(1),
        );
        assert_eq!(
            dates,
            vec![
                epoch("2026-10-25T13:00:00Z"),
                epoch("2026-11-01T14:00:00Z"),
                epoch("2026-11-15T14:00:00Z")
            ]
        );
    }

    #[test]
    fn detached_edits_and_cancellations_replace_original_instances() {
        let calendar = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:standup\nSUMMARY:Standup\nLOCATION:Room 2\nDTSTART:20260901T150000Z\nRRULE:FREQ=DAILY;COUNT=10\nEND:VEVENT\nBEGIN:VEVENT\nUID:standup\nRECURRENCE-ID:20260905T150000Z\nDTSTART:20260905T170000Z\nSUMMARY:Delayed standup\nSEQUENCE:2\nEND:VEVENT\nEND:VCALENDAR";
        let now = epoch("2026-09-05T12:00:00Z");
        let events = parse_ics_at(calendar, now);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].summary, "Delayed standup");
        assert_eq!(events[0].location, "Room 2");
        assert_eq!(events[0].start_epoch, epoch("2026-09-05T17:00:00Z") as u64);
        let cancelled = calendar.replace("SEQUENCE:2", "SEQUENCE:2\nSTATUS:CANCELLED");
        assert!(parse_ics_at(&cancelled, now).is_empty());
    }

    #[test]
    fn all_day_recurrence_and_duplicate_revisions_are_supported() {
        let calendar = "BEGIN:VEVENT\nUID:planning\nSUMMARY:Old\nDTSTART;VALUE=DATE:20260901\nRRULE:FREQ=DAILY;COUNT=6\nSEQUENCE:1\nEND:VEVENT\nBEGIN:VEVENT\nUID:planning\nSUMMARY:Planning\nDTSTART;VALUE=DATE:20260901\nRRULE:FREQ=DAILY;COUNT=6\nSEQUENCE:2\nEND:VEVENT";
        let now = DateTime::from_local(2026, 9, 5, 12, 0, 0.0)
            .unwrap()
            .to_unix();
        let events = parse_ics_at(calendar, now);
        assert_eq!(events.len(), 1);
        assert!(events[0].all_day);
        assert_eq!(events[0].summary, "Planning");
    }

    #[test]
    fn recurrence_results_and_processing_are_bounded() {
        let begin = epoch("2026-09-05T00:00:00Z");
        let text = "DTSTART:20260905T000000Z\nRRULE:FREQ=SECONDLY";
        let dates = recurrence_dates(
            text,
            begin,
            begin + 86400,
            Instant::now() + Duration::from_secs(1),
        );
        assert_eq!(dates.len(), 256);
        assert!(recurrence_dates(text, begin, begin + 86400, Instant::now()).is_empty());
    }

    #[test]
    fn embedded_alarm_cannot_override_event_details() {
        let props = ics_props("SUMMARY:Actual meeting\nDTSTART:20260905T120037Z\nBEGIN:VALARM\nSUMMARY:Alarm\nDTSTART:20260905T110000Z\nEND:VALARM");
        assert_eq!(props["SUMMARY"], "Actual meeting");
        assert_eq!(event_start(&props).unwrap().0.second(), 37);
    }

    #[test]
    fn unchanged_feed_stamps_match() {
        let stamp = FeedStamp {
            path: PathBuf::from("feed.ics"),
            dev: 1,
            ino: 2,
            len: 100,
            mtime_sec: 42,
            mtime_nsec: 123,
            ctime_sec: 42,
            ctime_nsec: 123,
        };
        assert_eq!(stamp, stamp.clone());
        let mut changed_mtime = stamp.clone();
        changed_mtime.mtime_nsec = 124;
        assert_ne!(stamp, changed_mtime);
        let mut changed_ctime = stamp.clone();
        changed_ctime.ctime_nsec = 124;
        assert_ne!(stamp, changed_ctime);
        let mut changed_ino = stamp.clone();
        changed_ino.ino = 3;
        assert_ne!(stamp, changed_ino);
        let mut changed_dev = stamp.clone();
        changed_dev.dev = 9;
        assert_ne!(stamp, changed_dev);
        let mut changed_len = stamp.clone();
        changed_len.len = 101;
        assert_ne!(stamp, changed_len);
    }

    #[test]
    fn expired_meetings_drop_after_one_hour() {
        let event = CalEvent {
            start_epoch: 1_000,
            end_epoch: 1_800,
            ..CalEvent::default()
        };
        assert!(!event_expired(&event, 1_800));
        assert!(!event_expired(&event, 1_000 + 3600));
        assert!(event_expired(&event, 1_000 + 3601));
        let all_day = CalEvent {
            all_day: true,
            start_epoch: 1_000,
            end_epoch: 1_800,
            ..CalEvent::default()
        };
        assert!(!event_expired(&all_day, 10_000));
    }

    struct TempCalDir(PathBuf);
    impl TempCalDir {
        fn new(label: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "naarchy-cal-{label}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempCalDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn make_local_ics(
        uid: &str,
        summary: &str,
        date: &str,
        start_hms: &str,
        end_hms: &str,
    ) -> String {
        format!(
            "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:{uid}\nSUMMARY:{summary}\nDTSTART:{date}T{start_hms}\nDTEND:{date}T{end_hms}\nEND:VEVENT\nEND:VCALENDAR\n"
        )
    }

    fn settled_wall_ns(dir: &Path) -> i128 {
        let mut max_ns: i128 = 0;
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            if let Ok(meta) = std::fs::symlink_metadata(entry.path()) {
                let m = (meta.mtime() as i128) * 1_000_000_000 + (meta.mtime_nsec() as i128);
                let c = (meta.ctime() as i128) * 1_000_000_000 + (meta.ctime_nsec() as i128);
                max_ns = max_ns.max(m).max(c);
            }
        }
        max_ns + 10_000_000_000
    }

    fn local_epoch(y: i32, m: i32, d: i32, h: i32, min: i32) -> i64 {
        DateTime::from_local(y, m, d, h, min, 0.0)
            .unwrap()
            .to_unix()
    }

    #[test]
    fn cache_hits_drop_expired_and_invalidate_on_day_tz_and_clock_rollback() {
        let tmp = TempCalDir::new("hits-day-tz");
        let path = tmp.0.join("a.ics");
        let ics = "BEGIN:VCALENDAR\n\
             BEGIN:VEVENT\nUID:e1\nSUMMARY:Morning\nDTSTART:20260905T090000\nDTEND:20260905T093000\nEND:VEVENT\n\
             BEGIN:VEVENT\nUID:e2\nSUMMARY:Afternoon\nDTSTART:20260905T150000\nDTEND:20260905T153000\nEND:VEVENT\n\
             END:VCALENDAR\n";
        std::fs::write(&path, ics).unwrap();
        let wall_ns = settled_wall_ns(&tmp.0);
        let cache = Mutex::new(None);
        let mut parses = 0;

        let now_0915 = local_epoch(2026, 9, 5, 9, 15);
        let bounds = local_day_bounds(now_0915).unwrap();
        let evs = today_from_cache_in(&tmp.0, now_0915, wall_ns, bounds, &cache, &mut parses);
        assert_eq!(parses, 1);
        assert_eq!(evs.len(), 2);

        // Advance past Morning's 1h expiry (10:05) — cache hit drops Morning without re-parsing.
        let now_1005 = local_epoch(2026, 9, 5, 10, 5);
        let evs2 = today_from_cache_in(&tmp.0, now_1005, wall_ns + 1, bounds, &cache, &mut parses);
        assert_eq!(parses, 1);
        assert_eq!(evs2.len(), 1);
        assert_eq!(evs2[0].summary, "Afternoon");

        // Local day-bounds shift (e.g., timezone/DST offset change at same now_epoch) invalidates.
        let shifted_bounds = (bounds.0 + 3600, bounds.1 + 3600);
        let _ = today_from_cache_in(
            &tmp.0,
            now_1005,
            wall_ns + 2,
            shifted_bounds,
            &cache,
            &mut parses,
        );
        assert_eq!(parses, 2);

        // Day rollover invalidates cache.
        let next_day = local_epoch(2026, 9, 6, 9, 0);
        let next_bounds = local_day_bounds(next_day).unwrap();
        let evs_next = today_from_cache_in(
            &tmp.0,
            next_day,
            wall_ns + 3,
            next_bounds,
            &cache,
            &mut parses,
        );
        assert_eq!(parses, 3);
        assert!(evs_next.is_empty());

        // Populate cache at 10:05 (Morning already expired during parse), then step clock back to 09:15:
        // must re-parse so Morning reappears.
        let evs_late =
            today_from_cache_in(&tmp.0, now_1005, wall_ns + 4, bounds, &cache, &mut parses);
        assert_eq!(parses, 4);
        assert_eq!(evs_late.len(), 1);
        let evs_back =
            today_from_cache_in(&tmp.0, now_0915, wall_ns + 5, bounds, &cache, &mut parses);
        assert_eq!(parses, 5);
        assert_eq!(evs_back.len(), 2);

        // Sub-second wall-clock step backwards at same now_epoch also invalidates.
        let _ = today_from_cache_in(&tmp.0, now_0915, wall_ns + 4, bounds, &cache, &mut parses);
        assert_eq!(parses, 6);
    }

    #[test]
    fn cache_invalidates_on_mtime_ctime_size_inode_and_same_tick_edits() {
        let tmp = TempCalDir::new("invalidation");
        let path = tmp.0.join("feed.ics");
        let ics_a = make_local_ics("u1", "Alpha", "20260905", "140000", "143000");
        let ics_b = make_local_ics("u1", "Bravo", "20260905", "140000", "143000");
        assert_eq!(ics_a.len(), ics_b.len());

        let now = local_epoch(2026, 9, 5, 12, 0);
        let bounds = local_day_bounds(now).unwrap();
        let cache = Mutex::new(None);
        let mut parses = 0;

        // 1. Same-tick / racy edit: write + read with wall_now_ns within racy margin -> never cached.
        std::fs::write(&path, &ics_a).unwrap();
        let meta0 = std::fs::symlink_metadata(&path).unwrap();
        let file_ns = ((meta0.mtime() as i128) * 1_000_000_000 + (meta0.mtime_nsec() as i128))
            .max((meta0.ctime() as i128) * 1_000_000_000 + (meta0.ctime_nsec() as i128));
        let evs = today_from_cache_in(&tmp.0, now, file_ns + 1_000, bounds, &cache, &mut parses);
        assert_eq!(evs[0].summary, "Alpha");
        assert!(
            lock_today_cache(&cache).is_none(),
            "racy stamp must not be cached"
        );

        // In-place same-length overwrite right after is immediately visible.
        std::fs::write(&path, &ics_b).unwrap();
        let evs = today_from_cache_in(&tmp.0, now, file_ns + 2_000, bounds, &cache, &mut parses);
        assert_eq!(evs[0].summary, "Bravo");
        assert_eq!(parses, 2);

        // Future timestamp (file mtime/ctime > wall_now_ns) must never be cached.
        let _ = today_from_cache_in(
            &tmp.0,
            now,
            file_ns - 1_000_000,
            bounds,
            &cache,
            &mut parses,
        );
        assert!(lock_today_cache(&cache).is_none());

        // 2. Settled read caches cleanly.
        let wall_ns = settled_wall_ns(&tmp.0);
        let evs = today_from_cache_in(&tmp.0, now, wall_ns, bounds, &cache, &mut parses);
        assert_eq!(evs[0].summary, "Bravo");
        let p_after_prime = parses;
        let _ = today_from_cache_in(&tmp.0, now, wall_ns + 1, bounds, &cache, &mut parses);
        assert_eq!(
            parses, p_after_prime,
            "settled unchanged file should hit cache"
        );

        // 3. Atomic rename replacement (new inode, identical length & preserved mtime).
        let replacement = tmp.0.join("feed.new");
        std::fs::write(&replacement, &ics_a).unwrap();
        let old_mtime = std::fs::symlink_metadata(&path)
            .unwrap()
            .modified()
            .unwrap();
        std::fs::File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_modified(old_mtime)
            .unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        let wall_ns2 = settled_wall_ns(&tmp.0);
        let evs = today_from_cache_in(&tmp.0, now, wall_ns2, bounds, &cache, &mut parses);
        assert_eq!(parses, p_after_prime + 1);
        assert_eq!(evs[0].summary, "Alpha");

        // 4. mtime-only change invalidates cache.
        let p_before_mtime = parses;
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
            .unwrap();
        let wall_ns3 = settled_wall_ns(&tmp.0);
        let _ = today_from_cache_in(&tmp.0, now, wall_ns3, bounds, &cache, &mut parses);
        assert_eq!(parses, p_before_mtime + 1);

        // 5. ctime-only change (chmod) invalidates cache.
        use std::os::unix::fs::PermissionsExt;
        let p_before_ctime = parses;
        let ctime_before = {
            let m = std::fs::symlink_metadata(&path).unwrap();
            (m.ctime(), m.ctime_nsec())
        };
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let mut ctime_after = {
            let m = std::fs::symlink_metadata(&path).unwrap();
            (m.ctime(), m.ctime_nsec())
        };
        if ctime_after == ctime_before {
            std::thread::sleep(Duration::from_millis(10));
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            let m = std::fs::symlink_metadata(&path).unwrap();
            ctime_after = (m.ctime(), m.ctime_nsec());
        }
        assert_ne!(ctime_after, ctime_before);
        let wall_ns4 = settled_wall_ns(&tmp.0);
        let _ = today_from_cache_in(&tmp.0, now, wall_ns4, bounds, &cache, &mut parses);
        assert_eq!(parses, p_before_ctime + 1);

        // 6. Deleting all feeds clears cache completely (drops memory) and returns empty.
        std::fs::remove_file(&path).unwrap();
        let evs = today_from_cache_in(&tmp.0, now, wall_ns4 + 1, bounds, &cache, &mut parses);
        assert!(evs.is_empty());
        assert!(lock_today_cache(&cache).is_none());
    }

    #[test]
    fn cache_skips_symlinks_fifos_dirs_and_never_caches_error_paths() {
        let tmp = TempCalDir::new("safety");
        let outside = TempCalDir::new("outside");
        let now = local_epoch(2026, 9, 5, 12, 0);
        let bounds = local_day_bounds(now).unwrap();
        let cache = Mutex::new(None);
        let mut parses = 0;

        // Prime cache with a valid regular feed.
        let good = tmp.0.join("a.ics");
        std::fs::write(
            &good,
            make_local_ics("g1", "Good", "20260905", "140000", "143000"),
        )
        .unwrap();
        let wall_ns = settled_wall_ns(&tmp.0);
        let evs = today_from_cache_in(&tmp.0, now, wall_ns, bounds, &cache, &mut parses);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].summary, "Good");
        assert!(lock_today_cache(&cache).is_some());

        // Add symlink .ics, FIFO .ics, and directory .ics — none may block or be followed.
        let secret = outside.0.join("secret.ics");
        std::fs::write(
            &secret,
            make_local_ics("s1", "Secret", "20260905", "150000", "153000"),
        )
        .unwrap();
        std::os::unix::fs::symlink(&secret, tmp.0.join("link.ics")).unwrap();
        std::fs::create_dir(tmp.0.join("subdir.ics")).unwrap();
        let fifo_path = tmp.0.join("pipe.ics");
        let fifo_c = std::ffi::CString::new(fifo_path.as_os_str().as_encoded_bytes()).unwrap();
        extern "C" {
            fn mkfifo(path: *const std::ffi::c_char, mode: u32) -> i32;
        }
        assert_eq!(unsafe { mkfifo(fifo_c.as_ptr(), 0o600) }, 0);

        let evs = today_from_cache_in(&tmp.0, now, wall_ns + 1, bounds, &cache, &mut parses);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].summary, "Good");
        assert_eq!(
            parses, 1,
            "ignored non-regular entries must not invalidate or be opened"
        );

        // Replace cached regular feed with a symlink -> cache invalidates and drops its events.
        std::fs::remove_file(&good).unwrap();
        std::os::unix::fs::symlink(&secret, &good).unwrap();
        let evs = today_from_cache_in(&tmp.0, now, wall_ns + 2, bounds, &cache, &mut parses);
        assert!(evs.is_empty());
        assert!(lock_today_cache(&cache).is_none());

        // Restore good feed, prime cache, then introduce invalid UTF-8 feed -> clears cache and does not cache partial.
        std::fs::remove_file(&good).unwrap();
        std::fs::write(
            &good,
            make_local_ics("g1", "Good", "20260905", "140000", "143000"),
        )
        .unwrap();
        let wall_ns2 = settled_wall_ns(&tmp.0);
        let evs = today_from_cache_in(&tmp.0, now, wall_ns2, bounds, &cache, &mut parses);
        assert_eq!(evs.len(), 1);
        assert!(lock_today_cache(&cache).is_some());

        let bad_utf8 = tmp.0.join("b.ics");
        std::fs::write(&bad_utf8, [0xff, 0xfe, 0xfd]).unwrap();
        let wall_ns3 = settled_wall_ns(&tmp.0);
        let p_before = parses;
        let evs = today_from_cache_in(&tmp.0, now, wall_ns3, bounds, &cache, &mut parses);
        assert_eq!(evs.len(), 1, "healthy feed still returns events");
        assert!(
            lock_today_cache(&cache).is_none(),
            "error path must clear stale cache and not cache partial results"
        );
        assert_eq!(parses, p_before + 1);
        // Subsequent call re-reads because partial error result was not cached.
        let _ = today_from_cache_in(&tmp.0, now, wall_ns3 + 1, bounds, &cache, &mut parses);
        assert_eq!(parses, p_before + 2);
        std::fs::remove_file(&bad_utf8).unwrap();

        // Oversized (>FEED_LIMIT) feed also clears cache and is never cached.
        let huge = tmp.0.join("huge.ics");
        {
            let f = std::fs::File::create(&huge).unwrap();
            f.set_len((FEED_LIMIT as u64) + 1).unwrap();
        }
        let wall_ns4 = settled_wall_ns(&tmp.0);
        let _ = today_from_cache_in(&tmp.0, now, wall_ns4, bounds, &cache, &mut parses);
        assert!(lock_today_cache(&cache).is_none());
        std::fs::remove_file(&huge).unwrap();

        // Unreadable feed (non-root) clears cache and is never cached.
        if crate::util::current_uid() != 0 {
            use std::os::unix::fs::PermissionsExt;
            let no_read = tmp.0.join("noread.ics");
            std::fs::write(&no_read, "BEGIN:VCALENDAR\nEND:VCALENDAR\n").unwrap();
            std::fs::set_permissions(&no_read, std::fs::Permissions::from_mode(0o000)).unwrap();
            let wall_ns5 = settled_wall_ns(&tmp.0);
            let _ = today_from_cache_in(&tmp.0, now, wall_ns5, bounds, &cache, &mut parses);
            assert!(lock_today_cache(&cache).is_none());
            std::fs::set_permissions(&no_read, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::remove_file(&no_read).unwrap();
        }
    }

    #[test]
    fn cache_enforces_bounds_and_recovers_from_poisoned_mutex() {
        let tmp = TempCalDir::new("bounds-poison");
        let now = local_epoch(2026, 9, 5, 12, 0);
        let bounds = local_day_bounds(now).unwrap();
        let cache = Mutex::new(None);
        let mut parses = 0;

        // Exceeding MAX_CACHED_EVENTS returns events cleanly without pinning unbounded cache.
        let mut big = String::from("BEGIN:VCALENDAR\n");
        for i in 0..=MAX_CACHED_EVENTS {
            big.push_str(&format!(
                "BEGIN:VEVENT\nUID:e-{i}\nSUMMARY:M{i}\nDTSTART:20260905T140000\nDTEND:20260905T143000\nEND:VEVENT\n"
            ));
        }
        big.push_str("END:VCALENDAR\n");
        let big_path = tmp.0.join("big.ics");
        std::fs::write(&big_path, big).unwrap();
        let wall_ns = settled_wall_ns(&tmp.0);
        let evs = today_from_cache_in(&tmp.0, now, wall_ns, bounds, &cache, &mut parses);
        assert_eq!(evs.len(), MAX_CACHED_EVENTS + 1);
        assert!(lock_today_cache(&cache).is_none());
        std::fs::remove_file(&big_path).unwrap();

        // Exceeding MAX_CACHED_FEEDS returns events cleanly without caching.
        for i in 0..=MAX_CACHED_FEEDS {
            let p = tmp.0.join(format!("f{i:03}.ics"));
            std::fs::write(
                &p,
                make_local_ics(&format!("u{i}"), "Ev", "20260905", "140000", "143000"),
            )
            .unwrap();
        }
        let wall_ns2 = settled_wall_ns(&tmp.0);
        let evs = today_from_cache_in(&tmp.0, now, wall_ns2, bounds, &cache, &mut parses);
        assert_eq!(evs.len(), MAX_CACHED_FEEDS + 1);
        assert!(lock_today_cache(&cache).is_none());

        // Poisoned mutex recovers cleanly and restores caching for subsequent hits.
        let poison_dir = TempCalDir::new("poison-rec");
        let p = poison_dir.0.join("ok.ics");
        std::fs::write(
            &p,
            make_local_ics("p1", "Recovered", "20260905", "140000", "143000"),
        )
        .unwrap();
        let poisoned_cache = std::sync::Arc::new(Mutex::new(None::<TodayCache>));
        let clone = poisoned_cache.clone();
        let _ = std::thread::spawn(move || {
            let _g = clone.lock().unwrap();
            panic!("intentional poison");
        })
        .join();
        assert!(poisoned_cache.is_poisoned());
        let wall_ns3 = settled_wall_ns(&poison_dir.0);
        let mut p_parses = 0;
        let evs = today_from_cache_in(
            &poison_dir.0,
            now,
            wall_ns3,
            bounds,
            &poisoned_cache,
            &mut p_parses,
        );
        assert_eq!(evs.len(), 1);
        assert_eq!(p_parses, 1);
        assert!(!poisoned_cache.is_poisoned());
        let evs2 = today_from_cache_in(
            &poison_dir.0,
            now,
            wall_ns3 + 1,
            bounds,
            &poisoned_cache,
            &mut p_parses,
        );
        assert_eq!(evs2.len(), 1);
        assert_eq!(p_parses, 1, "cache hit must succeed after poison recovery");
    }
}
