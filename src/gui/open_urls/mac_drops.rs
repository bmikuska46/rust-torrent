//! winit handles filenames on the window. Register browser URLs on its content view.
use objc2::{
    Encode, ffi, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool, Imp, Sel},
    sel,
};
use objc2_foundation::{NSArray, NSString};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

const TYPES: [&str; 3] = ["public.file-url", "public.url", "public.utf8-plain-text"];

fn sources(sender: &AnyObject) -> Vec<String> {
    // AppKit supplies an NSDraggingInfo for both callbacks.
    let board: Retained<AnyObject> = unsafe { msg_send![sender, draggingPasteboard] };
    let items: Option<Retained<NSArray<AnyObject>>> = unsafe { msg_send![&board, pasteboardItems] };
    let Some(items) = items else { return Vec::new() };
    item_sources(&items)
}

fn item_sources(items: &NSArray<AnyObject>) -> Vec<String> {
    items
        .iter()
        .filter_map(|item| {
            // A browser often supplies both a URL and display text for the same link.
            for kind in TYPES {
                let value: Option<Retained<NSString>> =
                    unsafe { msg_send![&item, stringForType: &*NSString::from_str(kind)] };
                if let Some(value) = value {
                    return super::source(&value.to_string(), kind == "public.file-url");
                }
            }
            None
        })
        .collect()
}

extern "C-unwind" fn entered(_: &AnyObject, _: Sel, sender: &AnyObject) -> usize {
    usize::from(!sources(sender).is_empty()) // NSDragOperationCopy
}

extern "C-unwind" fn perform(_: &AnyObject, _: Sel, sender: &AnyObject) -> Bool {
    let links = sources(sender);
    if links.is_empty() {
        return Bool::NO;
    }
    super::push(links);
    Bool::YES
}

pub fn register_drops(cc: &eframe::CreationContext<'_>) {
    let Ok(handle) = cc.window_handle() else { return };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return;
    };
    let types = NSArray::from_retained_slice(&TYPES.map(NSString::from_str));
    // The creation context lends us a live NSView on the main thread. Add only
    // missing methods, never replace winit's own implementations.
    unsafe {
        let view = handle.ns_view.cast::<AnyObject>().as_ref();
        if view.class().name() == c"NSView" {
            return;
        }
        let class = std::ptr::from_ref(view.class()).cast_mut();
        type Callback<T> = extern "C-unwind" fn(&AnyObject, Sel, &AnyObject) -> T;
        let copy = std::mem::transmute::<Callback<usize>, Imp>(entered);
        let drop = std::mem::transmute::<Callback<Bool>, Imp>(perform);
        let encoding = std::ffi::CString::new(format!("{}@:@", Bool::ENCODING)).unwrap();
        if ffi::class_addMethod(class, sel!(draggingEntered:), copy, c"Q@:@".as_ptr()).as_bool()
            && ffi::class_addMethod(class, sel!(draggingUpdated:), copy, c"Q@:@".as_ptr()).as_bool()
            && ffi::class_addMethod(class, sel!(performDragOperation:), drop, encoding.as_ptr()).as_bool()
        {
            let _: () = msg_send![view, registerForDraggedTypes: &*types];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_native_items_once_and_prefers_urls_over_titles() {
        objc2::rc::autoreleasepool(|_| unsafe {
            let item = |values: &[(&str, &str)]| {
                let item: Retained<AnyObject> = msg_send![objc2::class!(NSPasteboardItem), new];
                for (kind, text) in values {
                    let ok: bool =
                        msg_send![&item, setString: &*NSString::from_str(text), forType: &*NSString::from_str(kind)];
                    assert!(ok);
                }
                item
            };
            let link = "https://example.org/download?id=123&token=abc";
            let magnet = "magnet:?xt=urn:btih:0123456789012345678901234567890123456789";
            let file = "file:///tmp/test%20file.TORRENT";
            let items = NSArray::from_retained_slice(&[
                item(&[("public.url", link), ("public.utf8-plain-text", "https://example.org/")]),
                item(&[("public.utf8-plain-text", magnet)]),
                item(&[("public.file-url", file)]),
                item(&[("public.file-url", "file:///tmp/other.txt")]),
            ]);
            assert_eq!(item_sources(&items), [link, magnet, file]);
        });
    }
}
