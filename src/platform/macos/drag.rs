//! A program's offer (OSC 72) dragged out with an `NSDraggingSession` on the window's view: files
//! as file URLs, other data as one pasteboard item with every type.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSApplication, NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSession, NSDraggingSource, NSEvent, NSEventModifierFlags, NSEventType, NSImage, NSPasteboardItem, NSPasteboardTypeString, NSPasteboardWriting, NSView, NSWorkspace};
use objc2_foundation::{NSArray, NSData, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

use super::super::Unsupported;
use super::super::drag::{DragImage, Event, Payload, StartError};

thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    // The running session's source: AppKit does not keep it alive.
    static SOURCE: RefCell<Option<Retained<Source>>> = const { RefCell::new(None) };
    static OPERATIONS: std::cell::Cell<u8> = const { std::cell::Cell::new(1) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TermurionDragSource"]
    struct Source;

    unsafe impl NSObjectProtocol for Source {}

    unsafe impl NSDraggingSource for Source {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn mask(&self, _session: &NSDraggingSession, _context: NSDraggingContext) -> NSDragOperation {
            match OPERATIONS.get() {
                2 => NSDragOperation::Move,
                3 => NSDragOperation::Copy | NSDragOperation::Move,
                _ => NSDragOperation::Copy,
            }
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(&self, _session: &NSDraggingSession, _at: NSPoint, operation: NSDragOperation) {
            let canceled = operation == NSDragOperation::None;
            EVENTS.with_borrow_mut(|e| {
                if !canceled {
                    e.push(Event::Dropped);
                }
                e.push(Event::Finished { canceled });
            });
        }
    }
);

pub fn pointer_in(window: &Window) -> Option<(f32, f32)> {
    let Ok(RawWindowHandle::AppKit(h)) = window.window_handle().map(|h| h.as_raw()) else { return None };
    // SAFETY: winit's view lives while `window` is borrowed.
    let view: &NSView = unsafe { &*(h.ns_view.as_ptr() as *const NSView) };
    let at = view.convertPoint_fromView(view.window()?.mouseLocationOutsideOfEventStream(), None);
    let y = if view.isFlipped() { at.y } else { view.bounds().size.height - at.y };
    let scale = window.scale_factor();
    Some(((at.x * scale) as f32, (y * scale) as f32))
}

pub fn drops(_window: &Window) -> Result<(), Unsupported> {
    Ok(())
}

pub fn prepare(_window: &Window) {}

pub fn poll() -> Vec<Event> {
    EVENTS.take()
}

pub fn start(window: &Window, payload: Payload) -> Result<(), StartError> {
    let failed = |why: &str| StartError::Failed(why.to_string());
    let mtm = MainThreadMarker::new().ok_or_else(|| failed("not on the main thread"))?;
    let Ok(RawWindowHandle::AppKit(h)) = window.window_handle().map(|h| h.as_raw()) else { return Err(failed("no view")) };
    // SAFETY: winit's view lives while `window` is borrowed.
    let view: &NSView = unsafe { &*(h.ns_view.as_ptr() as *const NSView) };
    if NSEvent::pressedMouseButtons() & 1 == 0 {
        return Err(StartError::GestureGone);
    }
    let ns_window = view.window().ok_or_else(|| failed("no window"))?;
    // The drag begins from a mouse event: the one being handled, else one made where the pointer is.
    let current = NSApplication::sharedApplication(mtm).currentEvent().filter(|e| matches!(e.r#type(), NSEventType::LeftMouseDown | NSEventType::LeftMouseDragged));
    let event = match current {
        Some(e) => e,
        None => NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(NSEventType::LeftMouseDragged, ns_window.mouseLocationOutsideOfEventStream(), NSEventModifierFlags::empty(), 0.0, ns_window.windowNumber(), None, 0, 1, 1.0).ok_or_else(|| failed("no mouse event"))?,
    };
    let at = view.convertPoint_fromView(event.locationInWindow(), None);
    let picture = payload.image.as_ref().and_then(picture);
    let items: Vec<Retained<NSDraggingItem>> = if payload.files.is_empty() {
        let item = data_item(&payload).ok_or_else(|| failed("nothing to drag"))?;
        let writer: &ProtocolObject<dyn NSPasteboardWriting> = ProtocolObject::from_ref(&*item);
        vec![dragging_item(writer, at, 0, picture.as_deref())]
    } else {
        payload
            .files
            .iter()
            .enumerate()
            .filter_map(|(i, path)| {
                let path = NSString::from_str(path.to_str()?);
                let url = NSURL::fileURLWithPath(&path);
                let icon = picture.clone().unwrap_or_else(|| NSWorkspace::sharedWorkspace().iconForFile(&path));
                Some(dragging_item(ProtocolObject::from_ref(&*url), at, i, Some(&icon)))
            })
            .collect()
    };
    if items.is_empty() {
        return Err(failed("nothing to drag"));
    }
    OPERATIONS.set(payload.operations);
    // SAFETY: the plain NSObject initializer.
    let source: Retained<Source> = unsafe { msg_send![Source::alloc(mtm), init] };
    view.beginDraggingSessionWithItems_event_source(&NSArray::from_retained_slice(&items), &event, ProtocolObject::from_ref(&*source));
    SOURCE.set(Some(source));
    Ok(())
}

fn dragging_item(writer: &ProtocolObject<dyn NSPasteboardWriting>, at: NSPoint, index: usize, picture: Option<&NSImage>) -> Retained<NSDraggingItem> {
    let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), writer);
    let size = picture.map_or(NSSize::new(32.0, 32.0), |p| p.size());
    let shift = index as f64 * 6.0;
    let frame = NSRect::new(NSPoint::new(at.x - size.width / 2.0 + shift, at.y - size.height / 2.0), size);
    // SAFETY: an NSImage is what the frame's contents take.
    unsafe { item.setDraggingFrame_contents(frame, picture.map(|p| p.as_ref())) };
    item
}

/// Every offered type on one pasteboard item, under the system's name where it has one.
fn data_item(payload: &Payload) -> Option<Retained<NSPasteboardItem>> {
    let item = NSPasteboardItem::new();
    for (mime, data) in &payload.data {
        if mime == "text/plain" || mime.starts_with("text/plain;") {
            // SAFETY: AppKit's own type name.
            item.setString_forType(&NSString::from_str(&String::from_utf8_lossy(data)), unsafe { NSPasteboardTypeString });
        } else {
            let kind = match mime.as_str() {
                "image/png" => "public.png",
                "image/jpeg" => "public.jpeg",
                "image/tiff" => "public.tiff",
                "text/html" => "public.html",
                other => other,
            };
            item.setData_forType(&NSData::with_bytes(data), &NSString::from_str(kind));
        }
    }
    (!payload.data.is_empty()).then_some(item)
}

/// The program's thumbnail (raw pixels are turned into a PNG AppKit reads).
fn picture(image: &DragImage) -> Option<Retained<NSImage>> {
    let png = match image.format {
        100 => image.data.clone(),
        24 | 32 => {
            let color = if image.format == 32 { image::ExtendedColorType::Rgba8 } else { image::ExtendedColorType::Rgb8 };
            let mut out = Vec::new();
            image::ImageEncoder::write_image(image::codecs::png::PngEncoder::new(&mut out), &image.data, image.width, image.height, color).ok()?;
            out
        }
        _ => return None,
    };
    NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(&png))
}
