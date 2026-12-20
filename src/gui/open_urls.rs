//! Queue native drops and macOS open events for the UI thread.
//!
//! On macOS, winit does not forward open events. The Apple Event handlers go in
//! once AppKit says it will finish launching, which is after it installs its own defaults
//! and before it delivers the event that launched the app.

use std::sync::{Mutex, OnceLock};

use eframe::egui;

static QUEUE: Mutex<Vec<String>> = Mutex::new(Vec::new());
static CTX: OnceLock<egui::Context> = OnceLock::new();

fn push(sources: impl IntoIterator<Item = String>) {
    QUEUE.lock().unwrap().extend(sources);
    if let Some(ctx) = CTX.get() {
        ctx.request_repaint();
    }
}

/// Lets an arriving link wake the UI. Links that came before this wait in the queue.
pub fn attach(ctx: &egui::Context) {
    let _ = CTX.set(ctx.clone());
}

pub fn take() -> Vec<String> {
    std::mem::take(&mut *QUEUE.lock().unwrap())
}

#[cfg(target_os = "macos")]
pub use mac::listen;

#[cfg(not(target_os = "macos"))]
pub fn listen() {}

#[cfg(target_os = "macos")]
mod mac {
    use objc2::{
        ClassType, define_class, msg_send,
        rc::Retained,
        runtime::{AnyObject, NSObject},
        sel,
    };
    use objc2_foundation::NSString;

    const fn code(c: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*c)
    }
    const GET_URL: (u32, u32) = (code(b"GURL"), code(b"GURL"));
    const OPEN_DOCUMENTS: (u32, u32) = (code(b"aevt"), code(b"odoc"));
    const DIRECT_OBJECT: u32 = code(b"----");

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "RusTorrentOpenHandler"]
        struct Handler;

        impl Handler {
            #[unsafe(method(willFinishLaunching:))]
            fn will_finish_launching(&self, _note: &AnyObject) {
                unsafe {
                    let manager: Retained<AnyObject> = msg_send![objc2::class!(NSAppleEventManager), sharedAppleEventManager];
                    for ((class, id), selector) in
                        [(GET_URL, sel!(getUrl:withReply:)), (OPEN_DOCUMENTS, sel!(openDocuments:withReply:))]
                    {
                        let _: () = msg_send![&manager, setEventHandler: self, andSelector: selector, forEventClass: class, andEventID: id];
                    }
                }
            }

            #[unsafe(method(getUrl:withReply:))]
            fn get_url(&self, event: &AnyObject, _reply: &AnyObject) {
                let url = unsafe {
                    let param: Option<Retained<AnyObject>> = msg_send![event, paramDescriptorForKeyword: DIRECT_OBJECT];
                    param.and_then(|p| msg_send![&p, stringValue])
                };
                let url: Option<Retained<NSString>> = url;
                super::push(url.map(|u| u.to_string()));
            }

            #[unsafe(method(openDocuments:withReply:))]
            fn open_documents(&self, event: &AnyObject, _reply: &AnyObject) {
                let mut paths = Vec::new();
                unsafe {
                    let list: Option<Retained<AnyObject>> = msg_send![event, paramDescriptorForKeyword: DIRECT_OBJECT];
                    let Some(list) = list else { return };
                    let count: isize = msg_send![&list, numberOfItems];
                    // Apple Event lists count from 1.
                    for i in 1..=count {
                        let item: Option<Retained<AnyObject>> = msg_send![&list, descriptorAtIndex: i];
                        let url: Option<Retained<AnyObject>> = item.and_then(|d| msg_send![&d, fileURLValue]);
                        let path: Option<Retained<NSString>> = url.and_then(|u| msg_send![&u, path]);
                        paths.extend(path.map(|p| p.to_string()));
                    }
                }
                super::push(paths);
            }
        }
    );

    /// Call before the event loop starts, so the launch notification is not missed.
    pub fn listen() {
        let handler: Retained<Handler> = unsafe { msg_send![Handler::class(), new] };
        let name = NSString::from_str("NSApplicationWillFinishLaunchingNotification");
        unsafe {
            let center: Retained<AnyObject> = msg_send![objc2::class!(NSNotificationCenter), defaultCenter];
            let none: Option<&AnyObject> = None;
            let _: () = msg_send![&center, addObserver: &*handler, selector: sel!(willFinishLaunching:), name: &*name, object: none];
        }
        // The notification center and the event manager hold it weakly; it has to outlive the app.
        std::mem::forget(handler);
    }
}

#[cfg(target_os = "macos")]
mod mac_drops;
#[cfg(target_os = "macos")]
pub use mac_drops::register_drops;

fn source(text: &str, allow_file: bool) -> Option<String> {
    let text = text.trim();
    if text.chars().any(char::is_whitespace) {
        return None;
    }
    let url = url::Url::parse(text).ok()?;
    match url.scheme() {
        "magnet" if url.query().is_some() => Some(url.into()),
        "http" | "https" if url.has_host() => Some(url.into()),
        "file" if allow_file => {
            let path = url.to_file_path().ok()?;
            path.extension()?.eq_ignore_ascii_case("torrent").then(|| url.into())
        }
        _ => None,
    }
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::register_drops;

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(any(target_os = "linux", test))]
fn uri_list(text: &str) -> Vec<String> {
    text.lines().filter_map(|line| source(line, true)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_uri_lists_with_comments_and_multiple_sources() {
        let link = "https://example.org/download?id=123&token=abc";
        let magnet = "magnet:?xt=urn:btih:0123456789012345678901234567890123456789";
        let file = "file:///C:/test%20file.TORRENT";
        let list = format!("# comment\r\n{link}\r\n{magnet}\n{file}\nfile:///C:/other.txt\n");
        assert_eq!(uri_list(&list), [link, magnet, file]);
    }

    #[test]
    fn ignores_unrelated_text_and_local_paths_disguised_as_links() {
        for text in [
            "some text",
            "/tmp/file.torrent",
            "file:///C:/file.torrent",
            "javascript:alert(1)",
            "https://example.org/ title",
        ] {
            assert_eq!(source(text, false), None);
        }
    }
}
