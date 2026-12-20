use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};

mod wayland;
mod x11;
pub use wayland::Drops;

pub fn register(cc: &eframe::CreationContext<'_>) -> Option<Drops> {
    match cc.window_handle().ok()?.as_raw() {
        RawWindowHandle::Wayland(_) => {
            let RawDisplayHandle::Wayland(handle) = cc.display_handle().ok()?.as_raw() else {
                return None;
            };
            // The queue is owned by App, which is dropped before the event loop's display.
            let backend =
                unsafe { wayland_backend::client::Backend::from_foreign_display(handle.display.as_ptr().cast()) };
            return Drops::new(backend)
                .map_err(|e| eprintln!("Wayland drops unavailable: {e}"))
                .ok();
        }
        RawWindowHandle::Xlib(h) => x11::register(h.window as u32),
        RawWindowHandle::Xcb(h) => x11::register(h.window.get()),
        _ => {}
    }
    None
}

fn receive(mime: &str, bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let sources = if mime == "text/uri-list" {
        super::uri_list(text)
    } else {
        super::source(text, false).into_iter().collect()
    };
    if sources.is_empty() {
        return false;
    }
    super::push(sources);
    true
}
