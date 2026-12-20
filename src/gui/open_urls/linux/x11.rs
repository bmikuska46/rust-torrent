//! XdndProxy routes drops to a separate connection so winit cannot discard non-file URIs.
use x11rb::{
    connection::Connection,
    protocol::{Event, xproto::*},
    wrapper::ConnectionExt as _,
};

x11rb::atom_manager! {
    Atoms: Replies {
        XdndProxy, XdndAware, XdndEnter, XdndLeave, XdndPosition, XdndStatus,
        XdndDrop, XdndFinished, XdndSelection, XdndTypeList, XdndActionCopy,
        uri: b"text/uri-list", plain: b"text/plain", utf8: b"text/plain;charset=utf-8", UTF8_STRING,
    }
}

pub fn register(window: Window) {
    std::thread::spawn(move || {
        if let Err(e) = listen(window) {
            eprintln!("X11 drop handler stopped: {e}");
        }
    });
}

fn listen(window: Window) -> anyhow::Result<()> {
    let (conn, _) = x11rb::connect(None)?;
    let a = Atoms::new(&conn)?.reply()?;
    let proxy = conn.generate_id()?;
    conn.create_window(
        0,
        proxy,
        window,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
    )?
    .check()?;
    conn.change_property32(PropMode::REPLACE, proxy, a.XdndAware, AtomEnum::ATOM, &[5])?;
    for id in [proxy, window] {
        conn.change_property32(PropMode::REPLACE, id, a.XdndProxy, AtomEnum::WINDOW, &[proxy])?;
    }
    let reply = |to, kind, fields: [u32; 5]| {
        conn.send_event(
            false,
            to,
            EventMask::NO_EVENT,
            ClientMessageEvent::new(32, to, kind, fields),
        )
    };
    let mut destination = window;
    let mut source = 0;
    let mut target = 0;
    let mut pending = false;
    loop {
        conn.flush()?;
        match conn.wait_for_event()? {
            Event::DestroyNotify(_) => return Ok(()),
            Event::ClientMessage(msg) if msg.format == 32 => {
                let d = msg.data.as_data32();
                if msg.type_ == a.XdndEnter {
                    // Chromium addresses the proxy directly, GTK uses the original window.
                    // Echo the same destination in status and completion messages.
                    destination = msg.window;
                    source = d[0];
                    pending = false;
                    let types = if d[1] & 1 == 0 {
                        d[2..].to_vec()
                    } else {
                        // The source window may disappear when a drag is cancelled.
                        let Ok(list) = conn
                            .get_property(false, source, a.XdndTypeList, AtomEnum::ATOM, 0, 256)?
                            .reply()
                        else {
                            source = 0;
                            continue;
                        };
                        list.value32().into_iter().flatten().collect()
                    };
                    target = [a.uri, a.utf8, a.UTF8_STRING, a.plain]
                        .into_iter()
                        .find(|t| types.contains(t))
                        .unwrap_or(0);
                } else if d[0] == source && source != 0 {
                    if msg.type_ == a.XdndLeave {
                        source = 0;
                        pending = false;
                    } else if msg.type_ == a.XdndPosition {
                        let accept = u32::from(target != 0);
                        reply(
                            source,
                            a.XdndStatus,
                            [destination, accept | 2, 0, 0, accept * a.XdndActionCopy],
                        )?;
                    } else if msg.type_ == a.XdndDrop && target != 0 && !pending {
                        pending = true;
                        conn.convert_selection(proxy, a.XdndSelection, target, a.XdndSelection, d[2])?;
                    }
                }
            }
            Event::SelectionNotify(e) if pending && e.selection == a.XdndSelection && e.target == target => {
                let mut ok = false;
                if e.property == a.XdndSelection {
                    let data = conn
                        .get_property(true, proxy, e.property, AtomEnum::ANY, 0, 262144)?
                        .reply()?;
                    if data.format == 8 && data.bytes_after == 0 {
                        ok = super::receive(
                            if target == a.uri { "text/uri-list" } else { "text/plain" },
                            &data.value,
                        );
                    }
                }
                reply(
                    source,
                    a.XdndFinished,
                    [destination, ok as u32, if ok { a.XdndActionCopy } else { 0 }, 0, 0],
                )?;
                pending = false;
                source = 0;
            }
            _ => {}
        }
    }
}
