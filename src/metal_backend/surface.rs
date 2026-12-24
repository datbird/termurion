//! The window's layer: a sublayer of winit's view that follows the view's bounds and scale. On
//! macOS 14 and later a terminal window shows its own IOSurfaces on a plain `ContentsLayer`;
//! other windows get drawables from a `CAMetalLayer`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use objc2::rc::{Retained, Weak};
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject, ProtocolObject};
use objc2::{class, define_class, msg_send, sel, AllocAnyThread, ClassType, DefinedClass, MainThreadMarker};
use objc2_foundation::{ns_string, NSDictionary, NSRunLoop, NSRunLoopCommonModes, NSKeyValueChangeKey, NSKeyValueChangeNewKey, NSKeyValueObservingOptions, NSNumber, NSObjectNSKeyValueObserverRegistration, NSSize, NSString, NSValue};
use objc2_metal::{MTLCommandBuffer, MTLCommandBufferStatus, MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureUsage};
use objc2_quartz_core::{CADisplayLink, CAFrameRateRange, CALayer, CAMetalDrawable, CAMetalLayer};

/// The root layer a tracking layer follows, whether it still observes it, and the thread that
/// made it.
struct Tracking {
    root: Weak<CALayer>,
    observing: Cell<bool>,
    made_on: std::thread::ThreadId,
}

/// A layer class of `$super` that follows its root layer's bounds and scale (`TrackingLayer`
/// for drawables, `ContentsLayer` for the own surfaces).
macro_rules! tracking_layer {
    ($name:ident, $super:ident, $class:literal) => {
        define_class!(
            #[unsafe(super($super))]
            #[name = $class]
            #[ivars = Tracking]
            struct $name;

            impl $name {
                #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
                fn _observe_value(&self, key_path: Option<&NSString>, object: Option<&AnyObject>, change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>, context: *mut c_void) {
                    self.observe_value(key_path, object, change, context);
                }
            }
        );

        impl Drop for $name {
            fn drop(&mut self) {
                // `Surface::drop` stops observing on the owner's thread. Core Animation may still
                // let go of the layer itself on another thread later (a presented drawable, its
                // own deferred releases), which is safe for a layer out of the tree; the root's
                // observers never are.
                if self.ivars().observing.get() {
                    debug_assert_eq!(std::thread::current().id(), self.ivars().made_on, "the layer's observers were removed off its own thread");
                    self.stop_observing();
                }
            }
        }

        impl $name {
            /// Removes the observers from the root layer, once. On the thread that added them.
            fn stop_observing(&self) {
                if !self.ivars().observing.replace(false) {
                    return;
                }
                // The root layer may be gone already; then the observers went with it.
                if let Some(root) = self.ivars().root.load() {
                    // SAFETY: both observers were registered in `new`.
                    unsafe {
                        root.removeObserver_forKeyPath(self, ns_string!("contentsScale"));
                        root.removeObserver_forKeyPath(self, ns_string!("bounds"));
                    }
                }
            }

            fn context() -> *mut c_void {
                $name::class() as *const AnyClass as *mut c_void
            }

            fn new(root: &CALayer) -> Retained<$name> {
                let this = Self::alloc().set_ivars(Tracking { root: Weak::new(root), observing: Cell::new(true), made_on: std::thread::current().id() });
                // SAFETY: initializing a layer subclass with no requirements of its own.
                let this: Retained<Self> = unsafe { msg_send![super(this), init] };
                root.addSublayer(&this);
                // SAFETY: the observer is removed in `stop_observing`; the options ask for the
                // initial value too.
                unsafe {
                    for key in [ns_string!("contentsScale"), ns_string!("bounds")] {
                        root.addObserver_forKeyPath_options_context(&this, key, NSKeyValueObservingOptions::New | NSKeyValueObservingOptions::Initial, Self::context());
                    }
                }
                this
            }

            fn observe_value(&self, key_path: Option<&NSString>, object: Option<&AnyObject>, change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>, context: *mut c_void) {
                if context != Self::context() {
                    // SAFETY: the superclass's own observations go on to it unchanged.
                    return unsafe { msg_send![super(self), observeValueForKeyPath: key_path, ofObject: object, change: change, context: context] };
                }
                let Some(new) = change.and_then(|c| c.objectForKey(unsafe { NSKeyValueChangeNewKey })) else { return };
                without_animation(|| {
                    if key_path == Some(ns_string!("contentsScale")) {
                        if let Ok(n) = new.downcast::<NSNumber>() {
                            self.setContentsScale(n.as_cgfloat());
                        }
                    } else if key_path == Some(ns_string!("bounds")) {
                        if let Some(bounds) = new.downcast::<NSValue>().ok().and_then(|v| v.get_rect()) {
                            self.setFrame(bounds);
                        }
                    }
                });
            }
        }
    };
}

// The Metal layer is modeled on raw-window-metal 1.1.0's `ObserverLayer` (src/observer.rs): a
// CAMetalLayer subclass, added as a sublayer, that copies the root layer's bounds and
// contentsScale by key-value observing. It does not use the autoresizing mask (which rounds
// fractional bounds wrongly with auto layout on macOS 14 and later). This is the same layer,
// under its own class name, with each change made with implicit animations off.
tracking_layer!(TrackingLayer, CAMetalLayer, "TermurionMetalLayer");

// The own surfaces are shown as a plain layer's contents, as Ghostty's IOSurfaceLayer (a CALayer
// subclass): a CAMetalLayer's contents are its own, and setting them is undefined behavior.
tracking_layer!(ContentsLayer, CALayer, "TermurionContentsLayer");

/// The tracking layer a surface put in the tree.
enum Tracked {
    Metal(Retained<TrackingLayer>),
    Contents(Retained<ContentsLayer>),
}

impl Tracked {
    fn stop_observing(&self) {
        match self {
            Tracked::Metal(l) => l.stop_observing(),
            Tracked::Contents(l) => l.stop_observing(),
        }
    }
}

/// Runs `f` in a Core Animation transaction with implicit actions off, so the layer's frame, scale
/// and drawable size change at once and never animate behind the drawable.
fn without_animation(f: impl FnOnce()) {
    let tx = class!(CATransaction);
    // SAFETY: CATransaction's class methods; begin and commit pair up around `f`.
    unsafe {
        let _: () = msg_send![tx, begin];
        let _: () = msg_send![tx, setDisableActions: true];
    }
    f();
    // SAFETY: as above.
    unsafe {
        let _: () = msg_send![tx, commit];
    }
}

/// Commits this thread's open Core Animation transactions now, releasing the layers they hold.
fn flush_transactions() {
    // SAFETY: a CATransaction class method.
    unsafe {
        let _: () = msg_send![class!(CATransaction), flush];
    }
}

/// The format every window draws in (wgpu's first sRGB surface format on Metal).
pub const FORMAT: MTLPixelFormat = MTLPixelFormat::BGRA8Unorm_sRGB;

/// Drawables handed out and not yet done with: counted so a window never asks for one the layer
/// has none of (`nextDrawable` would wait, on the main thread).
#[derive(Default)]
struct Counted(AtomicUsize);

/// One drawable in flight. Clones share it; the count drops with the last clone, which a presented
/// frame's completed handler holds until the command buffer is done.
#[derive(Clone)]
pub struct InFlight(Arc<CountedGuard>);

struct CountedGuard(Arc<Counted>);

impl Drop for CountedGuard {
    fn drop(&mut self) {
        self.0 .0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl InFlight {
    /// Keeps this drawable counted until `cb` completes.
    pub fn until_done(&self, cb: &ProtocolObject<dyn MTLCommandBuffer>) {
        let held = self.clone();
        let handler = block2::RcBlock::new(move |_cb: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
            let _ = &held;
        });
        // SAFETY: Metal copies the block and calls it once the command buffer is done.
        unsafe { cb.addCompletedHandler(block2::RcBlock::as_ptr(&handler)) };
    }
}

/// What asking for a drawable gave.
pub enum Next {
    Drawable(Retained<ProtocolObject<dyn CAMetalDrawable>>, Retained<ProtocolObject<dyn MTLTexture>>, InFlight),
    /// One of the layer's own surfaces (`Surface::next_contents`): its index, for `show`, and its texture.
    Contents(usize, Retained<ProtocolObject<dyn MTLTexture>>),
    /// The window is fully covered: nothing to draw.
    Occluded,
    /// No drawable came.
    Timeout,
}

/// What the display link's callback leaves for the loop.
#[derive(Default)]
pub(super) struct Ticks {
    /// The link fired since the last `take_display_tick`.
    ticked: Cell<bool>,
    /// The time between the link's callbacks, in seconds: its own rate, which is the effect's
    /// where the display allows it, not the display's refresh.
    interval: Cell<f64>,
    /// The last callback's timestamp.
    last: Cell<f64>,
    /// A callback gap that did not match `interval`: a second one like it is the new rate.
    odd: Cell<f64>,
}

impl Ticks {
    /// The link starts again: the gap since its last callback before the pause is no interval,
    /// and an odd gap from then is no evidence; only the interval is kept.
    fn resume(&self) {
        self.last.set(0.0);
        self.odd.set(0.0);
    }

    fn tick(&self, at: f64) {
        self.ticked.set(true);
        let gap = at - self.last.replace(at);
        if !(gap > 0.0 && gap < 0.25) {
            return;
        }
        // One late callback (a busy main thread) does not change the rate; two alike do.
        let near = |a: f64, b: f64| (a - b).abs() < b * 0.25;
        if near(gap, self.interval.get()) || near(gap, self.odd.get()) {
            self.interval.set(gap);
            self.odd.set(0.0);
        } else {
            self.odd.set(gap);
        }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "TermurionDisplayTicker"]
    #[ivars = Rc<Ticks>]
    struct Ticker;

    impl Ticker {
        #[unsafe(method(tick:))]
        fn _tick(&self, link: &CADisplayLink) {
            // Waking the main loop is the point; the frame is asked for in its idle pass.
            self.ivars().tick(link.timestamp());
        }
    }
);

/// Wakes the main loop on the display link while an effect animates or a frame is owed, so a
/// frame starts right after the display let a surface go.
struct DisplayLink {
    link: Retained<CADisplayLink>,
    /// The frame gap the link runs for (None inside: the display's rate); None: no effect frames.
    running: Cell<Option<Option<Duration>>>,
    /// The rate `Ticks::interval` was measured for.
    measured: Cell<Option<Option<Duration>>>,
    paused: Cell<bool>,
}

impl DisplayLink {
    /// The view's display link, paused (macOS 14 and later).
    fn new(view: &NSObject, ticks: &Rc<Ticks>) -> Option<DisplayLink> {
        if !objc2::available!(macos = 14.0) {
            return None;
        }
        let ticker: Retained<Ticker> = {
            let this = Ticker::alloc().set_ivars(ticks.clone());
            // SAFETY: a plain NSObject subclass.
            unsafe { msg_send![super(this), init] }
        };
        // SAFETY: NSView's displayLinkWithTarget:selector: (macOS 14), checked above; the link
        // keeps its target, and `tick:` takes the link.
        let link: Option<Retained<CADisplayLink>> = unsafe { msg_send![view, displayLinkWithTarget: &*ticker, selector: sel!(tick:)] };
        let link = link?;
        link.setPaused(true);
        // The common modes, as winit's own wake timer.
        // SAFETY: the main run loop and a constant mode.
        unsafe { link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes) };
        Some(DisplayLink { link, running: Cell::new(None), measured: Cell::new(None), paused: Cell::new(true) })
    }

    /// Pauses the link when nothing wants it (no effect frames, no `owed` frame), runs it when
    /// something does.
    /// True when this unpaused the link.
    fn sync(&self, owed: bool) -> bool {
        let pause = self.running.get().is_none() && !owed;
        let changed = self.paused.replace(pause) != pause;
        if changed {
            self.link.setPaused(pause);
        }
        changed && !pause
    }
}

impl Drop for DisplayLink {
    fn drop(&mut self) {
        self.link.invalidate();
    }
}

/// `struct __IOSurface`, behind an `IOSurfaceRef`.
#[repr(C)]
struct IoSurfaceRef {
    _opaque: [u8; 0],
}

// SAFETY: the encoding Metal's `newTextureWithDescriptor:iosurface:plane:` declares.
unsafe impl objc2::encode::RefEncode for IoSurfaceRef {
    const ENCODING_REF: objc2::encode::Encoding = objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Struct("__IOSurface", &[]));
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceCreate(properties: *const c_void) -> *mut IoSurfaceRef;
    fn IOSurfaceIsInUse(surface: *const IoSurfaceRef) -> u8;
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    /// `kIOSurfaceColorSpace`, the property the window server reads a surface's color from.
    static kIOSurfaceColorSpace: *const c_void;
    fn IOSurfaceSetValue(surface: *const IoSurfaceRef, key: *const c_void, value: *const c_void);
}

#[cfg(test)]
#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceCopyValue(surface: *const IoSurfaceRef, key: *const c_void) -> *const c_void;
    fn IOSurfaceIncrementUseCount(surface: *const IoSurfaceRef);
    fn IOSurfaceDecrementUseCount(surface: *const IoSurfaceRef);
}

/// `struct CGColorSpace`, behind a `CGColorSpaceRef`.
#[repr(C)]
struct CgColorSpace {
    _opaque: [u8; 0],
}

// SAFETY: the encoding `CAMetalLayer`'s `setColorspace:` declares.
unsafe impl objc2::encode::RefEncode for CgColorSpace {
    const ENCODING_REF: objc2::encode::Encoding = objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Struct("CGColorSpace", &[]));
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static kCGColorSpaceExtendedLinearDisplayP3: *const c_void;
    static kCGColorSpaceExtendedLinearSRGB: *const c_void;
    static kCGColorSpaceDisplayP3: *const c_void;
    static kCGColorSpaceSRGB: *const c_void;
    fn CGColorSpaceCreateWithName(name: *const c_void) -> *mut CgColorSpace;
    fn CGColorSpaceCopyICCData(space: *const CgColorSpace) -> *const c_void;
}

#[cfg(test)]
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorSpaceGetName(space: *const CgColorSpace) -> *const c_void;
}

/// The primaries a window's color is in: sRGB, or Display P3 (the same transfer curve).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gamut {
    Srgb,
    DisplayP3,
}

impl Gamut {
    pub fn of(output_p3: bool) -> Gamut {
        if output_p3 { Gamut::DisplayP3 } else { Gamut::Srgb }
    }

    /// The name of the 8-bit space (the tag on a surface and on a drawable's layer).
    fn name(self) -> *const c_void {
        // SAFETY: constants of CoreGraphics.
        unsafe {
            match self {
                Gamut::Srgb => kCGColorSpaceSRGB,
                Gamut::DisplayP3 => kCGColorSpaceDisplayP3,
            }
        }
    }

    /// The name of the extended linear space a float EDR layer is in.
    fn linear_name(self) -> *const c_void {
        // SAFETY: constants of CoreGraphics.
        unsafe {
            match self {
                Gamut::Srgb => kCGColorSpaceExtendedLinearSRGB,
                Gamut::DisplayP3 => kCGColorSpaceExtendedLinearDisplayP3,
            }
        }
    }
}

/// A CoreFoundation object this code owns one reference of.
struct CfOwned(NonNull<c_void>);

impl Drop for CfOwned {
    fn drop(&mut self) {
        // SAFETY: the one reference a Create or Copy call gave.
        unsafe { core_foundation_sys::base::CFRelease(self.0.as_ptr().cast()) };
    }
}

/// The color space called `name`.
fn color_space(name: *const c_void) -> Option<CfOwned> {
    // SAFETY: a CoreGraphics call over one of its own names.
    NonNull::new(unsafe { CGColorSpaceCreateWithName(name) }.cast()).map(CfOwned)
}

/// Marks `surface` as holding `gamut`'s colors (an ICC profile on the surface), so the window
/// server composites it as that, not as the display's own space. Once per surface, never per frame.
fn tag_surface(surface: &IoSurface, gamut: Gamut) {
    let Some(space) = color_space(gamut.name()) else { return };
    // SAFETY: a live color space; the copy is ours to release.
    let Some(icc) = NonNull::new(unsafe { CGColorSpaceCopyICCData(space.0.as_ptr().cast()) }.cast_mut()).map(CfOwned) else { return };
    // SAFETY: a live surface; the property takes the data (which it retains).
    unsafe { IOSurfaceSetValue(surface.0.as_ptr(), kIOSurfaceColorSpace, icc.0.as_ptr()) };
}

/// An IOSurface, released when the last holder (the pool, a pending show) lets go.
struct IoSurface(NonNull<IoSurfaceRef>);

// SAFETY: an IOSurface is a thread-safe CoreFoundation object.
unsafe impl Send for IoSurface {}
unsafe impl Sync for IoSurface {}

impl Drop for IoSurface {
    fn drop(&mut self) {
        // SAFETY: the one reference IOSurfaceCreate gave.
        unsafe { core_foundation_sys::base::CFRelease(self.0.as_ptr().cast()) };
    }
}

/// What the completed handlers share: the layer they show surfaces on and the frame it shows.
struct Presenter {
    /// Taken out by `Surface::drop` on the main thread, so a handler never holds the layer's
    /// last reference: it only borrows it under the lock.
    layer: Mutex<Option<Retained<CALayer>>>,
    /// The serial of the frame the layer shows (0: none yet). A handler shows its frame only if
    /// it is newer, whatever order Metal runs the handlers in.
    shown: AtomicU64,
}

type Shown = block2::RcBlock<dyn Fn(NonNull<ProtocolObject<dyn MTLCommandBuffer>>)>;

/// A surface the window draws a frame into and the layer then shows as its contents, the way
/// Ghostty presents: no drawable is made per frame, so none of Core Animation's per-drawable
/// work (a shared event, frame pacing state, the layer's event queue) runs.
struct Target {
    surface: Arc<IoSurface>,
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
    /// Drawn into and its command buffer not done yet.
    pending: Arc<AtomicBool>,
    /// The serial of the frame drawn into it last (0: none, or one that failed).
    serial: Arc<AtomicU64>,
    /// The completed handler that shows it, made once so a frame makes no block.
    show: Shown,
    /// The primaries the surface is tagged with (None: never tagged, which reads as sRGB).
    tag: Cell<Option<Gamut>>,
}

/// How many surfaces a layer draws into at most (the drawables' count before).
const TARGETS: usize = 3;
/// `kCVPixelFormatType_32BGRA`, the drawables' own layout.
const BGRA: u32 = u32::from_be_bytes(*b"BGRA");

impl Target {
    fn new(device: &ProtocolObject<dyn MTLDevice>, presenter: &Arc<Presenter>, (w, h): (u32, u32), gamut: Gamut) -> Result<Target, String> {
        if super::fails_now(true) {
            return Err(format!("no surface of {w} x {h}"));
        }
        let keys = [ns_string!("IOSurfaceWidth"), ns_string!("IOSurfaceHeight"), ns_string!("IOSurfaceBytesPerElement"), ns_string!("IOSurfacePixelFormat")];
        let values = [NSNumber::new_u32(w), NSNumber::new_u32(h), NSNumber::new_u32(4), NSNumber::new_u32(BGRA)];
        let values: Vec<&NSNumber> = values.iter().map(|v| &**v).collect();
        let props = NSDictionary::from_slices(&keys, &values);
        // SAFETY: an NSDictionary is a CFDictionary; the keys are IOSurface's property names.
        let surface = NonNull::new(unsafe { IOSurfaceCreate(Retained::as_ptr(&props).cast()) }).ok_or_else(|| format!("no surface of {w} x {h}"))?;
        let surface = Arc::new(IoSurface(surface));
        // SAFETY: a plain 2D descriptor; the window keeps its size inside the limit.
        let desc = unsafe { MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(FORMAT, w as usize, h as usize, false) };
        // As the drawables: drawn into and readable (the layer was not framebuffer only).
        desc.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
        desc.setStorageMode(if device.hasUnifiedMemory() { MTLStorageMode::Shared } else { MTLStorageMode::Managed });
        // SAFETY: a texture over plane 0 of a BGRA surface of the descriptor's size and layout.
        let texture: Option<Retained<ProtocolObject<dyn MTLTexture>>> = unsafe { msg_send![device, newTextureWithDescriptor: &*desc, iosurface: surface.0.as_ptr(), plane: 0usize] };
        let texture = texture.ok_or_else(|| format!("no Metal texture over a surface of {w} x {h}"))?;
        let (pending, serial) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let show = {
            let (presenter, surface, pending, serial) = (presenter.clone(), surface.clone(), pending.clone(), serial.clone());
            block2::RcBlock::new(move |cb: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                // SAFETY: Metal hands the handler the live command buffer it completed.
                if unsafe { cb.as_ref() }.status() == MTLCommandBufferStatus::Completed {
                    let frame = serial.load(Ordering::Acquire);
                    let layer = presenter.layer.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(layer) = layer.as_ref().filter(|_| frame > presenter.shown.load(Ordering::Acquire)) {
                        // On Metal's completion queue: Core Animation takes property changes
                        // from any thread in an explicit transaction, so the main loop never
                        // wakes for it.
                        without_animation(|| {
                            // SAFETY: an IOSurface is valid layer contents.
                            let contents: &AnyObject = unsafe { surface.0.cast::<AnyObject>().as_ref() };
                            unsafe { layer.setContents(Some(contents)) };
                        });
                        // This thread has no run loop to commit an implicit transaction, which
                        // would keep the layer until some later flush on it.
                        flush_transactions();
                        presenter.shown.store(frame, Ordering::Release);
                    }
                }
                pending.store(false, Ordering::Release);
            })
        };
        let target = Target { surface, texture, pending, serial, show, tag: Cell::new(None) };
        target.retag(gamut);
        Ok(target)
    }

    /// Tags the surface with `gamut` when it is not already so. An untagged surface is sRGB, so
    /// the usual case sets nothing.
    fn retag(&self, gamut: Gamut) {
        if self.tag.get().unwrap_or(Gamut::Srgb) != gamut {
            tag_surface(&self.surface, gamut);
            self.tag.set(Some(gamut));
        }
    }

    /// Free to draw into: its frame is done and the layer shows a later one (or it never showed
    /// one), and the window server no longer uses it.
    fn free(&self, presenter: &Presenter) -> bool {
        self.free_with(presenter, || {})
    }

    /// `free`, with `between` run after the pending flag is read and before the shown serial is
    /// (tests put a completed handler there). The order matters: the handler stores the shown
    /// serial and then clears `pending` (both Release), so a `pending` read as false (Acquire)
    /// guarantees the shown serial read after it is at least that handler's. Read the other way
    /// round, a handler finishing in between leaves the surface it just put on screen looking
    /// free.
    fn free_with(&self, presenter: &Presenter, between: impl FnOnce()) -> bool {
        if self.pending.load(Ordering::Acquire) {
            return false;
        }
        between();
        let shown = presenter.shown.load(Ordering::Acquire);
        let serial = self.serial.load(Ordering::Acquire);
        // SAFETY: a live surface.
        (serial == 0 || serial != shown) && unsafe { IOSurfaceIsInUse(self.surface.0.as_ptr()) } == 0
    }
}

pub struct Surface {
    pub layer: Retained<CAMetalLayer>,
    /// None on macOS before 14, for egui windows and in tests: effect frames then follow the loop timer.
    display: Option<DisplayLink>,
    /// The link's ticks (tests tick them by hand).
    ticks: Rc<Ticks>,
    /// Frames go to `targets` (`next_contents`), not to drawables.
    contents: bool,
    /// A frame found no free surface: the link runs for it until a tick asks for it again.
    owed: Cell<bool>,
    presenter: Arc<Presenter>,
    /// The surfaces `next_contents` hands out, all of `targets_size`.
    targets: RefCell<Vec<Target>>,
    targets_size: Cell<(u32, u32)>,
    /// Where the search for a free surface starts: the one after the last handed out, so the
    /// one shown longest ago goes first.
    next_target: Cell<usize>,
    /// The last frame's serial.
    serial: Cell<u64>,
    /// The layer in the tree: `layer` itself for drawables, a plain `ContentsLayer` for the own
    /// surfaces (then `layer` is in no tree and never shown).
    shown: Retained<CALayer>,
    /// The tracking layer in the tree (all but `detached`), to stop its observers in drop.
    tracking: Option<Tracked>,
    /// The root layer the tracking layers sit under (None: a layer in no tree, which never swaps).
    root: Option<Weak<CALayer>>,
    /// Made to show its own surfaces: the way back from the EDR layer.
    own_contents: bool,
    /// What the layer's color space says now: the extended linear space of `Some(gamut)` with EDR
    /// on, or None for an 8-bit layer.
    edr: Cell<Option<Gamut>>,
    /// The primaries an 8-bit drawable layer is tagged with (the path before macOS 14).
    drawable_tag: Cell<Gamut>,
    /// Drawables out and not done with.
    in_flight: Arc<Counted>,
    /// The layers are opaque (every window but a see-through one).
    opaque: Cell<bool>,
    /// Test layers keep their root here.
    _root: Option<Retained<CALayer>>,
}

/// The drawables a layer has (`configure_as`).
const DRAWABLES: usize = 3;

impl Surface {
    fn with(layer: Retained<CAMetalLayer>, shown: Retained<CALayer>, tracking: Option<Tracked>, display: Option<DisplayLink>, ticks: Rc<Ticks>, root: Option<&CALayer>, keep_root: Option<Retained<CALayer>>) -> Surface {
        let contents = matches!(tracking, Some(Tracked::Contents(_)));
        let presenter = Arc::new(Presenter { layer: Mutex::new(contents.then(|| shown.clone())), shown: AtomicU64::new(0) });
        let root = root.filter(|_| tracking.is_some()).map(Weak::new);
        Surface {
            layer,
            shown,
            display,
            ticks,
            contents,
            owed: Cell::new(false),
            presenter,
            targets: RefCell::default(),
            targets_size: Cell::new((0, 0)),
            next_target: Cell::new(0),
            serial: Cell::new(0),
            tracking,
            root,
            own_contents: contents,
            edr: Cell::new(None),
            drawable_tag: Cell::new(Gamut::Srgb),
            in_flight: Arc::default(),
            opaque: Cell::new(true),
            _root: keep_root,
        }
    }

    /// A drawable layer tracking `root`.
    fn drawables(root: &CALayer, display: Option<DisplayLink>, ticks: Rc<Ticks>) -> Surface {
        let t = TrackingLayer::new(root);
        let shown = Retained::into_super(Retained::into_super(t.clone()));
        Surface::with(t.clone().into_super(), shown, Some(Tracked::Metal(t)), display, ticks, Some(root), None)
    }

    /// A plain layer tracking `root` that shows the own surfaces; the CAMetalLayer is in no tree.
    fn own_surfaces(root: &CALayer, display: Option<DisplayLink>, ticks: Rc<Ticks>, keep_root: Option<Retained<CALayer>>) -> Surface {
        let c = ContentsLayer::new(root);
        let shown = Retained::into_super(c.clone());
        Surface::with(CAMetalLayer::new(), shown, Some(Tracked::Contents(c)), display, ticks, Some(root), keep_root)
    }

    /// The root layer of `ns_view`, which is made layer-backed. Main thread only.
    fn root_of(ns_view: NonNull<c_void>) -> Result<(&'static NSObject, Retained<CALayer>), String> {
        MainThreadMarker::new().ok_or("the Metal layer must be made on the main thread")?;
        // SAFETY: winit's AppKit handle is a live NSView, alive as long as its window.
        let view: &NSObject = unsafe { ns_view.cast().as_ref() };
        let _: () = unsafe { msg_send![view, setWantsLayer: true] };
        let root: Option<Retained<CALayer>> = unsafe { msg_send![view, layer] };
        Ok((view, root.ok_or("the view has no layer")?))
    }

    /// A new layer over the whole of `ns_view` that shows drawables (an egui window). Main thread only.
    pub fn attach(ns_view: NonNull<c_void>) -> Result<Surface, String> {
        let (_, root) = Self::root_of(ns_view)?;
        Ok(Surface::drawables(&root, None, Rc::default()))
    }

    /// A terminal window's layer over `ns_view`: on macOS 14 and later it shows its own
    /// surfaces, paced by the view's display link. Main thread only.
    pub fn attach_terminal(ns_view: NonNull<c_void>) -> Result<Surface, String> {
        let (view, root) = Self::root_of(ns_view)?;
        let ticks: Rc<Ticks> = Rc::default();
        Ok(match DisplayLink::new(view, &ticks) {
            Some(display) => Surface::own_surfaces(&root, Some(display), ticks, None),
            None => Surface::drawables(&root, None, ticks),
        })
    }

    /// A layer in no window (tests).
    #[cfg(test)]
    pub fn detached() -> Surface {
        let layer = CAMetalLayer::new();
        let shown = Retained::into_super(layer.clone());
        Surface::with(layer, shown, None, None, Rc::default(), None, None)
    }

    /// A tracking layer under `root`, a layer in no window (tests).
    #[cfg(test)]
    pub fn under(root: &CALayer) -> Surface {
        Surface::drawables(root, None, Rc::default())
    }

    /// A tracking layer under a root of its own that shows its own surfaces, with ticks given by
    /// hand (`tick`) instead of a display link (tests).
    #[cfg(test)]
    pub fn contents_for_tests() -> Surface {
        let root = CALayer::new();
        Surface::own_surfaces(&root, None, Rc::default(), Some(root.clone()))
    }

    /// The layer in the tree, which shows the frames (tests).
    #[cfg(test)]
    pub fn shown_layer(&self) -> &CALayer {
        &self.shown
    }

    /// Drawables out and not done with (tests).
    #[cfg(test)]
    pub fn drawables_in_flight(&self) -> usize {
        self.in_flight.0.load(Ordering::Acquire)
    }

    /// Surface `i`'s texture (tests).
    #[cfg(test)]
    pub fn target_texture(&self, i: usize) -> Retained<ProtocolObject<dyn MTLTexture>> {
        self.targets.borrow()[i].texture.clone()
    }

    /// Whether the layer's color space is the extended linear one of `gamut` (tests).
    #[cfg(test)]
    pub fn colorspace_is(&self, gamut: Gamut) -> bool {
        let space: *const CgColorSpace = unsafe { msg_send![&*self.layer, colorspace] };
        // SAFETY: a color space the layer holds, or null.
        !space.is_null() && unsafe { core_foundation_sys::base::CFEqual(CGColorSpaceGetName(space).cast(), gamut.linear_name().cast()) } != 0
    }

    /// Whether the layer has no color space (tests).
    #[cfg(test)]
    pub fn colorspace_is_none(&self) -> bool {
        let space: *const CgColorSpace = unsafe { msg_send![&*self.layer, colorspace] };
        space.is_null()
    }

    /// Whether the layer asks for EDR content (tests).
    #[cfg(test)]
    pub fn wants_edr(&self) -> bool {
        let on: Bool = unsafe { msg_send![&*self.layer, wantsExtendedDynamicRangeContent] };
        on.as_bool()
    }

    /// Whether surface `i` carries `gamut`'s ICC profile as its color space property (tests).
    #[cfg(test)]
    pub fn surface_is_tagged(&self, i: usize, gamut: Gamut) -> bool {
        let targets = self.targets.borrow();
        let Some(space) = color_space(gamut.name()) else { return false };
        let Some(icc) = NonNull::new(unsafe { CGColorSpaceCopyICCData(space.0.as_ptr().cast()) }.cast_mut()).map(CfOwned) else { return false };
        // SAFETY: a live surface; the copy is ours to release.
        let got = NonNull::new(unsafe { IOSurfaceCopyValue(targets[i].surface.0.as_ptr(), kIOSurfaceColorSpace) }.cast_mut()).map(CfOwned);
        got.is_some_and(|g| unsafe { core_foundation_sys::base::CFEqual(g.0.as_ptr().cast(), icc.0.as_ptr().cast()) } != 0)
    }

    /// Whether surface `i` has no color space property: untagged, which reads as sRGB (tests).
    #[cfg(test)]
    pub fn surface_is_untagged(&self, i: usize) -> bool {
        let targets = self.targets.borrow();
        // SAFETY: a live surface.
        let got = NonNull::new(unsafe { IOSurfaceCopyValue(targets[i].surface.0.as_ptr(), kIOSurfaceColorSpace) }.cast_mut()).map(CfOwned);
        got.is_none()
    }

    /// A display tick, as the link's callback gives it (tests).
    #[cfg(test)]
    pub fn tick(&self) {
        self.ticks.ticked.set(true);
    }

    /// How many surfaces the layer has made (tests).
    #[cfg(test)]
    pub fn targets_made(&self) -> usize {
        self.targets.borrow().len()
    }

    /// Holds surface `i` as the window server would while it shows it, or lets it go (tests).
    #[cfg(test)]
    pub fn hold_in_server(&self, i: usize, held: bool) {
        let targets = self.targets.borrow();
        let s = targets[i].surface.0.as_ptr();
        // SAFETY: a live surface; each hold is let go once.
        unsafe {
            if held {
                IOSurfaceIncrementUseCount(s);
            } else {
                IOSurfaceDecrementUseCount(s);
            }
        }
    }

    /// Sets the layer up for `device` at `w` by `h` pixels and `scale`: sRGB, readable (not
    /// framebuffer only), synced to the display, opaque unless see-through (`set_opaque`). The frame and scale normally come from the
    /// root layer (`TrackingLayer`); a layer with no root takes `scale` here.
    pub fn configure(&self, device: &ProtocolObject<dyn MTLDevice>, size: (u32, u32), scale: f64) {
        self.configure_as(device, size, scale, FORMAT, false);
    }

    /// `configure` in `format`; `framebuffer_only` for a layer whose drawables are only drawn
    /// into (an egui window's, as wgpu-hal sets it for a render-attachment-only surface).
    pub fn configure_as(&self, device: &ProtocolObject<dyn MTLDevice>, (w, h): (u32, u32), scale: f64, format: MTLPixelFormat, framebuffer_only: bool) {
        // Made again on the next frame, for this device and size.
        self.targets.borrow_mut().clear();
        let l = &self.layer;
        l.setDevice(Some(device));
        l.setPixelFormat(format);
        l.setFramebufferOnly(framebuffer_only);
        // wgpu-hal sets desired_maximum_frame_latency + 1 drawables: the app asks for 2, so 3.
        l.setMaximumDrawableCount(DRAWABLES);
        l.setDisplaySyncEnabled(true);
        // A drawable request gives up after a second (the frame is skipped and asked for again)
        // rather than waiting on the window server with no limit on the main thread.
        l.setAllowsNextDrawableTimeout(true);
        l.setOpaque(self.opaque.get());
        without_animation(|| {
            match l.superlayer() {
                Some(root) => {
                    l.setFrame(root.bounds());
                    l.setContentsScale(root.contentsScale());
                }
                None => l.setContentsScale(scale),
            }
            l.setDrawableSize(NSSize::new(f64::from(w.max(1)), f64::from(h.max(1))));
        });
        if self.contents {
            // The plain layer showing the own surfaces gets what the CAMetalLayer had in its place.
            let c = &self.shown;
            c.setOpaque(self.opaque.get());
            without_animation(|| match c.superlayer() {
                Some(root) => {
                    c.setFrame(root.bounds());
                    c.setContentsScale(root.contentsScale());
                }
                None => c.setContentsScale(scale),
            });
        }
    }

    /// Sets the opaque flag of the CAMetalLayer and of the layer that shows the frames (the same
    /// layer for drawables); kept for every later `configure_as`.
    pub fn set_opaque(&self, opaque: bool) {
        self.opaque.set(opaque);
        self.layer.setOpaque(opaque);
        self.shown.setOpaque(opaque);
    }

    /// The layer shows drawables of an EDR float layer in `gamut` (the Wide surface): a window
    /// that showed its own surfaces swaps its plain layer for a `CAMetalLayer` in the tree. The
    /// caller configures the layer's format next (`configure_as`).
    pub fn enter_edr(&mut self, gamut: Gamut) -> Result<(), String> {
        if self.contents {
            let root = self.root.as_ref().and_then(Weak::load).ok_or("the window's layer is gone")?;
            let t = TrackingLayer::new(&root);
            // In the old layer's place in the tree, not on top of it.
            t.removeFromSuperlayer();
            root.insertSublayer_above(&t, Some(&self.shown));
            self.retire_tracking();
            // A frame still on its way for the old layer must not show on a later one.
            *self.presenter.layer.lock().unwrap_or_else(|e| e.into_inner()) = None;
            self.presenter.shown.store(self.serial.get(), Ordering::Release);
            self.targets.borrow_mut().clear();
            self.shown = Retained::into_super(Retained::into_super(t.clone()));
            self.layer = t.clone().into_super();
            self.tracking = Some(Tracked::Metal(t));
            self.contents = false;
        }
        self.set_edr(Some(gamut));
        Ok(())
    }

    /// The way back from `enter_edr`: an 8-bit layer again, and for a window that showed its own
    /// surfaces, its plain layer in place of the `CAMetalLayer`.
    pub fn leave_edr(&mut self) -> Result<(), String> {
        self.set_edr(None);
        self.drawable_tag.set(Gamut::Srgb);
        if self.own_contents && !self.contents {
            let Some(root) = self.root.as_ref().and_then(Weak::load) else { return Err("the window's layer is gone".to_string()) };
            let c = ContentsLayer::new(&root);
            c.removeFromSuperlayer();
            root.insertSublayer_above(&c, Some(&self.shown));
            self.retire_tracking();
            let shown: Retained<CALayer> = Retained::into_super(c.clone());
            *self.presenter.layer.lock().unwrap_or_else(|e| e.into_inner()) = Some(shown.clone());
            self.presenter.shown.store(self.serial.get(), Ordering::Release);
            self.shown = shown;
            self.layer = CAMetalLayer::new();
            self.tracking = Some(Tracked::Contents(c));
            self.contents = true;
        }
        Ok(())
    }

    /// Takes the tracking layer out of the tree and stops its observers.
    fn retire_tracking(&self) {
        if let Some(t) = &self.tracking {
            t.stop_observing();
        }
        self.shown.removeFromSuperlayer();
    }

    /// EDR on in the extended linear space of `gamut`, or off and no color space (an 8-bit layer).
    fn set_edr(&self, gamut: Option<Gamut>) {
        if self.edr.replace(gamut) == gamut {
            return;
        }
        let space = gamut.and_then(|g| color_space(g.linear_name()));
        let ptr = space.as_ref().map_or(std::ptr::null_mut(), |s| s.0.as_ptr().cast::<CgColorSpace>());
        let l = &self.layer;
        // SAFETY: `wantsExtendedDynamicRangeContent` and `colorspace` are CAMetalLayer's own
        // (macOS 10.11 and 10.15); the color space is retained by the layer.
        unsafe {
            let _: () = msg_send![&**l, setWantsExtendedDynamicRangeContent: Bool::new(gamut.is_some())];
            let _: () = msg_send![&**l, setColorspace: ptr];
        }
    }

    /// Tags an 8-bit drawable layer (no own surfaces: macOS before 14) with the primaries its
    /// frames carry. Only a change touches the layer.
    pub fn tag_drawables(&self, gamut: Gamut) {
        if self.contents || self.edr.get().is_some() || self.drawable_tag.replace(gamut) == gamut {
            return;
        }
        let space = (gamut == Gamut::DisplayP3).then(|| color_space(gamut.name())).flatten();
        let ptr = space.as_ref().map_or(std::ptr::null_mut(), |s| s.0.as_ptr().cast::<CgColorSpace>());
        // SAFETY: as `set_edr`.
        unsafe {
            let _: () = msg_send![&*self.layer, setColorspace: ptr];
        }
    }

    /// A float layer takes the primaries the frames are drawn in (the display's gamut changed
    /// under it): only a change touches the layer.
    pub fn follow_gamut(&self, gamut: Gamut) {
        if self.edr.get().is_some_and(|g| g != gamut) {
            self.set_edr(Some(gamut));
        }
    }

    /// Whether the layer is in EDR mode in `gamut`'s extended linear space.
    pub fn edr(&self) -> Option<Gamut> {
        self.edr.get()
    }

    /// Runs the display link for effect frames `gap` apart (None inside: the display's rate), or
    /// stops it for effects (None; it still runs for an owed frame).
    pub fn follow_display(&self, gap: Option<Option<Duration>>) {
        let Some(d) = &self.display else { return };
        if d.running.replace(gap) != gap {
            // The link ticks at the effect's own rate where the display allows it; 0 is the
            // display's rate, which is also what an owed frame alone waits for.
            let fps = gap.flatten().map_or(0.0, |g| (1.0 / g.as_secs_f64()).round() as f32);
            d.link.setPreferredFrameRateRange(CAFrameRateRange { minimum: fps, maximum: fps, preferred: fps });
            if let Some(gap) = gap.filter(|g| d.measured.replace(Some(*g)) != Some(*g)) {
                // A new rate: until the link's own callbacks say otherwise. The same rate again
                // after a pause keeps the interval measured for it.
                self.ticks.interval.set(gap.map_or(1.0 / 60.0, |g| g.as_secs_f64()));
                self.ticks.last.set(0.0);
            }
            self.ticks.ticked.set(false);
        }
        if d.sync(self.owed.get()) {
            self.ticks.resume();
        }
    }

    /// The time between display link ticks while effect frames follow it; None when they
    /// follow the loop timer.
    pub fn display_period(&self) -> Option<Duration> {
        self.display.as_ref().filter(|d| d.running.get().is_some())?;
        Some(Duration::from_secs_f64(self.ticks.interval.get().clamp(1.0 / 480.0, 1.0 / 10.0)))
    }

    /// Whether the link fired since the last call, and whether that tick is the one an owed
    /// frame waits for (then it is no longer owed).
    pub fn take_display_tick(&self) -> crate::gpu_window::DisplayTick {
        let ticked = self.ticks.ticked.replace(false);
        // A tick with no effect frames comes at the display's rate (an owed frame): the interval
        // it measures is not the effect rate's any more, so a resumed rate measures again.
        if let Some(d) = self.display.as_ref().filter(|d| ticked && d.running.get().is_none()) {
            d.measured.set(None);
        }
        let owed = ticked && self.owed.get();
        if owed {
            self.set_owed(false);
        }
        crate::gpu_window::DisplayTick { ticked, owed }
    }

    fn set_owed(&self, owed: bool) {
        self.owed.set(owed);
        if self.display.as_ref().is_some_and(|d| d.sync(owed)) {
            self.ticks.resume();
        }
    }

    /// The next drawable, unless the window is covered (wgpu-hal `acquire_texture`).
    pub fn next(&self) -> Next {
        if self.occluded() {
            return Next::Occluded;
        }
        // Every drawable is out: asking now would wait for one. The frame is owed, and the next
        // display tick asks again.
        if self.in_flight.0.load(Ordering::Acquire) >= DRAWABLES {
            self.set_owed(true);
            return Next::Timeout;
        }
        let next = objc2::rc::autoreleasepool(|_| match self.layer.nextDrawable() {
            Some(d) => {
                let t = d.texture();
                self.in_flight.0.fetch_add(1, Ordering::AcqRel);
                Next::Drawable(d, t, InFlight(Arc::new(CountedGuard(self.in_flight.clone()))))
            }
            None => Next::Timeout,
        });
        if matches!(next, Next::Timeout) {
            self.set_owed(true);
        }
        next
    }

    /// Whether frames go to the layer's own surfaces (`next_contents`) rather than drawables:
    /// terminal windows with the display link only (macOS 14 and later), since nothing else
    /// paces them.
    pub fn shows_contents(&self) -> bool {
        self.contents
    }

    /// A free surface of `size` (tagged `gamut`) to draw the next frame into, unless the window is covered; then
    /// `show` puts it on screen once the frame's command buffer completes. Timeout: none is free
    /// (drawn into and not done, shown now, or still used by the window server); the frame is
    /// then owed and the next display tick asks for it again. Err: a surface could not be made.
    pub fn next_contents(&self, device: &ProtocolObject<dyn MTLDevice>, size: (u32, u32), gamut: Gamut) -> Result<Next, String> {
        if self.occluded() {
            return Ok(Next::Occluded);
        }
        let size = (size.0.max(1), size.1.max(1));
        let mut targets = self.targets.borrow_mut();
        if self.targets_size.replace(size) != size {
            // A frame still on its way keeps its own surface alive until it is shown.
            targets.clear();
        }
        let start = self.next_target.get();
        let n = targets.len();
        let i = match (0..n).map(|k| (start + k) % n).find(|&i| targets[i].free(&self.presenter)) {
            Some(i) => i,
            None if n < TARGETS => {
                targets.push(Target::new(device, &self.presenter, size, gamut)?);
                n
            }
            None => {
                drop(targets);
                self.set_owed(true);
                return Ok(Next::Timeout);
            }
        };
        // A surface the window server no longer uses: tagging it now races nothing.
        targets[i].retag(gamut);
        let serial = self.serial.get() + 1;
        self.serial.set(serial);
        targets[i].serial.store(serial, Ordering::Release);
        targets[i].pending.store(true, Ordering::Release);
        self.next_target.set(i + 1);
        Ok(Next::Contents(i, targets[i].texture.clone()))
    }

    /// Shows surface `i` once `cb` completes, unless a later frame was shown first.
    pub fn show(&self, i: usize, cb: &ProtocolObject<dyn MTLCommandBuffer>) {
        let targets = self.targets.borrow();
        let Some(t) = targets.get(i) else { return };
        // SAFETY: Metal copies the block (a retain: it is already on the heap) and calls it
        // once the command buffer is done.
        unsafe { cb.addCompletedHandler(block2::RcBlock::as_ptr(&t.show)) };
    }

    /// Gives surface `i` back unshown: its frame failed or never reached a command buffer. A
    /// command buffer that drew into it runs before any later one on the queue that draws into
    /// it again.
    pub fn give_back(&self, i: usize) {
        if let Some(t) = self.targets.borrow().get(i) {
            t.serial.store(0, Ordering::Release);
            t.pending.store(false, Ordering::Release);
        }
    }

    /// Whether the window holding the layer is fully covered.
    fn occluded(&self) -> bool {
        const VISIBLE: usize = 1 << 1;
        let mut current: Option<Retained<CALayer>> = Some(self.shown.clone());
        while let Some(layer) = current {
            if let Some(delegate) = layer.delegate() {
                let window: Option<Retained<NSObject>> = unsafe { msg_send![&*delegate, window] };
                return window.is_some_and(|w| {
                    let state: usize = unsafe { msg_send![&*w, occlusionState] };
                    state & VISIBLE == 0
                });
            }
            current = layer.superlayer();
        }
        false
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // The handlers of frames still on their way lose the layer here, on this thread, so its
        // last reference goes with `self.shown` below and never on Metal's completion queue.
        let layer = self.presenter.layer.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(layer);
        // The root's observers go here, on the owner's thread, whoever lets go of the layer last
        // (on the drawable path a presented drawable can, on Metal's thread).
        if let Some(t) = &self.tracking {
            t.stop_observing();
        }
        self.shown.removeFromSuperlayer();
        // A thread with no run loop (a test's) commits its implicit transaction here, so the
        // layers it holds are let go on this thread.
        if MainThreadMarker::new().is_none() {
            flush_transactions();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A surface is free only once a later frame replaced it on screen; a handler finishing
    /// between `free`'s two reads (the frame it just showed is this surface's) must not make it
    /// look free.
    #[test]
    fn a_handler_finishing_mid_check_never_frees_the_shown_surface() {
        let device = &super::super::test_device().device;
        let presenter = Presenter { layer: Mutex::new(None), shown: AtomicU64::new(2) };
        let t = Target::new(device, &Arc::new(Presenter { layer: Mutex::new(None), shown: AtomicU64::new(0) }), (8, 8), Gamut::Srgb).unwrap();
        // Frame 5 is drawn into it and its command buffer not done.
        t.serial.store(5, Ordering::Release);
        t.pending.store(true, Ordering::Release);
        // The handler shows frame 5, as `Target::new`'s block does: shown, then pending.
        let complete = || {
            presenter.shown.store(5, Ordering::Release);
            t.pending.store(false, Ordering::Release);
        };
        let ran = Cell::new(false);
        assert!(!t.free_with(&presenter, || ran.set(true)), "pending: drawn into, not done");
        // With `pending` read first, a handler that finishes right after that read is the same
        // as one that finishes after the check.
        assert!(!ran.get(), "nothing runs after a pending read");
        complete();
        assert!(!t.free(&presenter), "it is on screen");
        // Its pending flag is clear now. A later frame shown between the two reads is seen: the
        // shown serial is read after `pending`, not before it.
        assert!(t.free_with(&presenter, || presenter.shown.store(6, Ordering::Release)), "a later frame replaced it");
        assert!(t.free(&presenter), "and afterwards");
    }
}
