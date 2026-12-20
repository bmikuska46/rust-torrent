//! Attach a data device to winit's existing Wayland connection. Only read an
//! offer after a drop, never on hover or clipboard selection changes.
use calloop::{
    EventLoop,
    ping::{Ping, PingSource, make_ping},
};
use calloop_wayland_source::WaylandSource;
use std::{
    io::{ErrorKind, Read},
    os::{fd::AsFd, unix::net::UnixStream},
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, delegate_noop, event_created_child,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::{DndAction, WlDataDeviceManager},
        wl_data_offer::{self, WlDataOffer},
        wl_registry::WlRegistry,
        wl_seat::WlSeat,
    },
};

pub struct Drops {
    stop: Ping,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[derive(Default)]
struct State {
    stop: bool,
    drag: Option<(WlDataOffer, String)>,
    transfers: Vec<Transfer>,
}

struct Transfer {
    offer: WlDataOffer,
    mime: String,
    reader: UnixStream,
    bytes: Vec<u8>,
    start: Instant,
}

impl Drops {
    pub fn new(backend: wayland_backend::client::Backend) -> anyhow::Result<Self> {
        let (stop, signal) = make_ping()?;
        let worker = std::thread::Builder::new()
            .name("wayland-drops".into())
            .spawn(move || {
                if let Err(e) = listen(Connection::from_backend(backend), signal) {
                    eprintln!("Wayland drop handler stopped: {e}");
                }
            })?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for Drops {
    fn drop(&mut self) {
        // The worker borrows winit's display. Stop before that display goes away.
        self.stop.ping();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn listen(conn: Connection, signal: PingSource) -> anyhow::Result<()> {
    let (globals, queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let manager: WlDataDeviceManager = globals.bind(&qh, 3..=3, ())?;
    let seat: WlSeat = globals.bind(&qh, 1..=7, ())?;
    let device = manager.get_data_device(&seat, &qh, ());
    let mut events = EventLoop::<State>::try_new()?;
    events
        .handle()
        .insert_source(signal, |_, _, state| state.stop = true)
        .map_err(|e| e.error)?;
    WaylandSource::new(conn.clone(), queue)
        .insert(events.handle())
        .map_err(|e| e.error)?;
    let mut state = State::default();
    while !state.stop {
        let timeout = (!state.transfers.is_empty()).then_some(Duration::from_millis(15));
        events.dispatch(timeout, &mut state)?;
        state.transfers.retain_mut(Transfer::pending);
    }
    device.release();
    conn.flush()?;
    Ok(())
}

impl Transfer {
    fn pending(&mut self) -> bool {
        let result = (&self.reader)
            .take(1024 * 1024 + 1 - self.bytes.len() as u64)
            .read_to_end(&mut self.bytes);
        if self.bytes.len() <= 1024 * 1024 {
            match result {
                Ok(_) => {
                    super::receive(&self.mime, &self.bytes);
                    self.offer.finish();
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock && self.start.elapsed() < Duration::from_secs(5) => {
                    return true;
                }
                _ => {}
            }
        }
        self.offer.destroy();
        false
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ignore WlDataDeviceManager);

type Formats = std::sync::Mutex<Vec<String>>;

impl Dispatch<WlDataOffer, Formats> for State {
    fn event(
        _: &mut Self,
        _: &WlDataOffer,
        event: wl_data_offer::Event,
        formats: &Formats,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            formats.lock().unwrap().push(mime_type);
        }
    }
}

impl Dispatch<WlDataDevice, ()> for State {
    event_created_child!(State, WlDataDevice, [0 => (WlDataOffer, Formats::default())]);

    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wl_data_device::Event::*;
        match event {
            Selection { id: Some(offer) } => offer.destroy(),
            Enter {
                serial,
                id: Some(offer),
                ..
            } => {
                let mime = offer.data::<Formats>().and_then(|types| {
                    let types = types.lock().unwrap();
                    ["text/uri-list", "text/plain;charset=utf-8", "text/plain", "UTF8_STRING"]
                        .into_iter()
                        .find(|t| types.iter().any(|m| m == t))
                        .map(str::to_owned)
                });
                offer.accept(serial, mime.clone());
                if let Some(mime) = mime {
                    offer.set_actions(DndAction::Copy, DndAction::Copy);
                    state.drag = Some((offer, mime));
                } else {
                    offer.destroy();
                }
            }
            Leave => {
                if let Some((offer, _)) = state.drag.take() {
                    offer.destroy()
                }
            }
            Drop => {
                let Some((offer, mime)) = state.drag.take() else { return };
                if let Ok((reader, writer)) = UnixStream::pair()
                    && reader.set_nonblocking(true).is_ok()
                {
                    offer.receive(mime.clone(), writer.as_fd());
                    state.transfers.push(Transfer {
                        offer,
                        mime,
                        reader,
                        bytes: Vec::new(),
                        start: Instant::now(),
                    });
                } else {
                    offer.destroy();
                }
            }
            _ => {}
        }
    }
}
