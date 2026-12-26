use crate::services::{Event, EventTx, RawClip};
use std::collections::HashMap;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{event_created_child, Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_device_v1::{
    Event as ExtDeviceEvent, ExtDataControlDeviceV1, EVT_DATA_OFFER_OPCODE as EXT_DATA_OFFER_OPCODE,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_manager_v1::ExtDataControlManagerV1;
use wayland_protocols::ext::data_control::v1::client::ext_data_control_offer_v1::ExtDataControlOfferV1;
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_device_v1::{
    Event as ZwlrDeviceEvent, ZwlrDataControlDeviceV1,
    EVT_DATA_OFFER_OPCODE as ZWLR_DATA_OFFER_OPCODE,
};
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1;
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_offer_v1::ZwlrDataControlOfferV1;
use wl_clipboard_rs::paste::{self as wpaste};

fn read_current() -> Option<RawClip> {
    // Prefer images, then text.
    for mime in ["image/png", "text/plain;charset=utf-8", "text/plain"] {
        let attempt = wpaste::get_contents(
            wpaste::ClipboardType::Regular,
            wpaste::Seat::Unspecified,
            wpaste::MimeType::Specific(mime),
        );
        if let Ok((mut pipe, actual)) = attempt {
            if let Ok(buf) = read_clipboard(&mut pipe) {
                if buf.is_empty() {
                    continue;
                }
                return Some(RawClip {
                    mime: actual,
                    data: buf,
                });
            }
        }
    }
    None
}

/// Clipboard owners can stop writing without closing their pipe. Poll with a
/// total deadline so one broken owner cannot permanently stop clipboard history.
fn read_clipboard(reader: &mut (impl Read + AsRawFd)) -> std::io::Result<Vec<u8>> {
    read_clipboard_with_timeout(reader, Duration::from_secs(2))
}

fn read_clipboard_with_timeout(
    reader: &mut (impl Read + AsRawFd),
    timeout: Duration,
) -> std::io::Result<Vec<u8>> {
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    extern "C" {
        fn poll(fds: *mut PollFd, count: usize, timeout_ms: i32) -> i32;
    }
    let deadline = Instant::now() + timeout;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        let mut fd = PollFd {
            fd: reader.as_raw_fd(),
            events: 1,
            revents: 0,
        };
        // `fd` is live for the call; count matches the one-element allocation.
        let ready = unsafe { poll(&mut fd, 1, remaining.as_millis().max(1) as i32) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if ready == 0 {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        let count = match reader.read(&mut chunk) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if count == 0 {
            return Ok(bytes);
        }
        if bytes.len() + count > 8 * 1024 * 1024 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
}

fn content_hash(c: &RawClip) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    c.mime.hash(&mut h);
    c.data.hash(&mut h);
    h.finish()
}

fn emit_if_new(tx: &EventTx, last_hash: &mut u64) {
    let Some(clip) = read_current() else {
        return;
    };
    let hv = content_hash(&clip);
    if hv != *last_hash {
        *last_hash = hv;
        tx.send(Event::ClipNew(clip));
    }
}

fn poll_loop(tx: EventTx, mut last_hash: u64) {
    loop {
        std::thread::sleep(Duration::from_millis(1500));
        emit_if_new(&tx, &mut last_hash);
    }
}

#[derive(Clone)]
enum Offer {
    Zwlr(ZwlrDataControlOfferV1),
    Ext(ExtDataControlOfferV1),
}

impl Offer {
    fn destroy(&self) {
        match self {
            Offer::Zwlr(offer) => offer.destroy(),
            Offer::Ext(offer) => offer.destroy(),
        }
    }
}

impl PartialEq for Offer {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Offer::Zwlr(a), Offer::Zwlr(b)) => a.id() == b.id(),
            (Offer::Ext(a), Offer::Ext(b)) => a.id() == b.id(),
            _ => false,
        }
    }
}

enum Device {
    Zwlr(ZwlrDataControlDeviceV1),
    Ext(ExtDataControlDeviceV1),
}

impl Device {
    fn destroy(&self) {
        match self {
            Device::Zwlr(device) => device.destroy(),
            Device::Ext(device) => device.destroy(),
        }
    }
}

struct WatchState {
    seats: Vec<WlSeat>,
    devices: Vec<Device>,
    offers: HashMap<u32, Offer>,
    current_offer: Option<Offer>,
    dirty: bool,
    finished: bool,
    ext_manager: Option<ExtDataControlManagerV1>,
    wlr_manager: Option<ZwlrDataControlManagerV1>,
}

fn take_offer(offers: &mut HashMap<u32, Offer>, offer: Offer) -> Offer {
    offers.remove(&offer_protocol_id(&offer)).unwrap_or(offer)
}

fn offer_protocol_id(offer: &Offer) -> u32 {
    match offer {
        Offer::Zwlr(offer) => offer.id().protocol_id(),
        Offer::Ext(offer) => offer.id().protocol_id(),
    }
}

fn destroy_primary_offer(offers: &mut HashMap<u32, Offer>, offer: Option<Offer>) {
    if let Some(offer) = offer {
        take_offer(offers, offer).destroy();
    }
}

impl WatchState {
    fn bind_devices(&mut self, qh: &QueueHandle<Self>) {
        for device in self.devices.drain(..) {
            device.destroy();
        }
        for seat in &self.seats {
            if let Some(manager) = &self.ext_manager {
                self.devices
                    .push(Device::Ext(manager.get_data_device(seat, qh, ())));
            } else if let Some(manager) = &self.wlr_manager {
                self.devices
                    .push(Device::Zwlr(manager.get_data_device(seat, qh, ())));
            }
        }
    }

    fn replace_offer(&mut self, next: Option<Offer>) {
        if self.current_offer == next {
            if let Some(offer) = next {
                offer.destroy();
            }
            return;
        }
        if let Some(prev) = self.current_offer.take() {
            prev.destroy();
        }
        self.current_offer = next;
        self.dirty = true;
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for WatchState {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for WatchState {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: <WlSeat as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlManagerV1, ()> for WatchState {
    fn event(
        _: &mut Self,
        _: &ExtDataControlManagerV1,
        _: <ExtDataControlManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrDataControlManagerV1, ()> for WatchState {
    fn event(
        _: &mut Self,
        _: &ZwlrDataControlManagerV1,
        _: <ZwlrDataControlManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlDeviceV1, ()> for WatchState {
    fn event(
        state: &mut Self,
        _: &ExtDataControlDeviceV1,
        event: ExtDeviceEvent,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ExtDeviceEvent::DataOffer { id } => {
                state.offers.insert(id.id().protocol_id(), Offer::Ext(id));
            }
            ExtDeviceEvent::Selection { id } => {
                let next = id.map(|offer| take_offer(&mut state.offers, Offer::Ext(offer)));
                state.replace_offer(next);
            }
            ExtDeviceEvent::PrimarySelection { id } => {
                destroy_primary_offer(&mut state.offers, id.map(Offer::Ext));
            }
            ExtDeviceEvent::Finished => {
                state.finished = true;
            }
            _ => {}
        }
    }

    event_created_child!(WatchState, ExtDataControlDeviceV1, [
        EXT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ZwlrDataControlDeviceV1, ()> for WatchState {
    fn event(
        state: &mut Self,
        _: &ZwlrDataControlDeviceV1,
        event: ZwlrDeviceEvent,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ZwlrDeviceEvent::DataOffer { id } => {
                state.offers.insert(id.id().protocol_id(), Offer::Zwlr(id));
            }
            ZwlrDeviceEvent::Selection { id } => {
                let next = id.map(|offer| take_offer(&mut state.offers, Offer::Zwlr(offer)));
                state.replace_offer(next);
            }
            ZwlrDeviceEvent::PrimarySelection { id } => {
                destroy_primary_offer(&mut state.offers, id.map(Offer::Zwlr));
            }
            ZwlrDeviceEvent::Finished => {
                state.finished = true;
            }
            _ => {}
        }
    }

    event_created_child!(WatchState, ZwlrDataControlDeviceV1, [
        ZWLR_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for WatchState {
    fn event(
        _: &mut Self,
        _: &ExtDataControlOfferV1,
        _: <ExtDataControlOfferV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrDataControlOfferV1, ()> for WatchState {
    fn event(
        _: &mut Self,
        _: &ZwlrDataControlOfferV1,
        _: <ZwlrDataControlOfferV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

fn watch_loop(tx: &EventTx, last_hash: &mut u64) -> Result<(), ()> {
    let conn = Connection::connect_to_env().map_err(|_| ())?;
    let (globals, mut queue) = registry_queue_init::<WatchState>(&conn).map_err(|_| ())?;
    let qh = queue.handle();
    let ext_manager = globals.bind(&qh, 1..=1, ()).ok();
    let wlr_manager = globals.bind(&qh, 1..=1, ()).ok();
    if ext_manager.is_none() && wlr_manager.is_none() {
        return Err(());
    }
    let registry = globals.registry().clone();
    let seats = globals.contents().with_list(|list| {
        list.iter()
            .filter(|global| global.interface == WlSeat::interface().name && global.version >= 1)
            .map(|global| registry.bind(global.name, 1, &qh, ()))
            .collect::<Vec<_>>()
    });
    if seats.is_empty() {
        return Err(());
    }
    let mut state = WatchState {
        seats,
        devices: Vec::new(),
        offers: HashMap::new(),
        current_offer: None,
        dirty: true,
        finished: false,
        ext_manager,
        wlr_manager,
    };
    state.bind_devices(&qh);
    queue.roundtrip(&mut state).map_err(|_| ())?;
    emit_if_new(tx, last_hash);
    state.dirty = false;
    loop {
        queue.blocking_dispatch(&mut state).map_err(|_| ())?;
        if state.finished {
            return Err(());
        }
        if state.dirty {
            // Collapse offer/mime bursts into one clipboard read.
            std::thread::sleep(Duration::from_millis(40));
            let _ = queue.dispatch_pending(&mut state);
            state.dirty = false;
            emit_if_new(tx, last_hash);
        }
    }
}

/// Watches the Wayland clipboard and reports genuinely-new content.
///
/// Uses data-control selection events so unchanged clipboard payloads are not
/// re-read on a timer. Falls back to the historical 1.5s poll if the compositor
/// does not advertise ext-data-control or wlr-data-control.
pub fn spawn(tx: EventTx) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut last_hash: u64 = 0;
        if watch_loop(&tx, &mut last_hash).is_err() {
            if last_hash == 0 {
                emit_if_new(&tx, &mut last_hash);
            }
            poll_loop(tx, last_hash);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    #[test]
    fn detects_edits_between_identical_head_and_tail() {
        let first = RawClip {
            mime: "text/plain".into(),
            data: vec![b'a'; 1024],
        };
        let mut second = first.clone();
        second.data[512] = b'b';
        assert_ne!(content_hash(&first), content_hash(&second));
    }

    #[test]
    fn reads_complete_pipe_and_rejects_stalled_owner() {
        let (mut reader, mut writer) = UnixStream::pair().unwrap();
        writer.write_all(b"clipboard").unwrap();
        writer.shutdown(std::net::Shutdown::Write).unwrap();
        assert_eq!(read_clipboard(&mut reader).unwrap(), b"clipboard");
        let (mut reader, _writer) = UnixStream::pair().unwrap();
        assert_eq!(
            read_clipboard_with_timeout(&mut reader, Duration::from_millis(50))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::TimedOut
        );
    }
}
