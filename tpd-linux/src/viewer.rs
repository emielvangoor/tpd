//! `tpd-linux view --service <name>`: the test viewer, a display server (tpd-display) in a window.
//!
//! What tpd is on the real display, this is on any Mac: it owns the surfaces the VM draws into
//! (`tpd-linux run --display <name>`), shows each frame the VM hands over as the contents of its
//! window's layer, and sends the window's keyboard and pointer events back as evdev events. It
//! runs as a launchd job whose `MachServices` declares `<name>` (scripts/linux-window.sh).

use std::cell::{Cell, RefCell};
use std::ptr::{NonNull, null_mut};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result};
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSEvent, NSEventMask, NSEventType, NSScreen,
    NSView, NSWindow, NSWindowCollectionBehavior, NSWindowDidResignKeyNotification, NSWindowStyleMask,
    NSWindowWillCloseNotification,
};
use objc2_core_foundation::CFRetained;
use objc2_foundation::{NSNotification, NSNotificationCenter, NSOperationQueue, NSPoint, NSRect, NSSize, ns_string};
use objc2_io_surface::IOSurfaceRef;
use objc2_quartz_core::{CALayer, CATransaction};
use tpd_display::{DisplayConfig, InputEvent, SURFACES, Server, ServerEvent, bgra_surface};

use crate::mac_input::{Keyboard, Location, Pointer};

/// The density the guest is told: a Retina MacBook panel's, at which Hyprland (like macOS) picks
/// scale 2; at 192 dpi it picked 1.5.
const DPI: u32 = 220;

/// What the server's events act on: the surfaces, the layer that shows one and the server that
/// gets the surface back.
struct Shown {
    surfaces: Vec<CFRetained<IOSurfaceRef>>,
    layer: Retained<CALayer>,
    /// Set once, before the application runs and so before any event is acted on.
    server: OnceLock<Server>,
    /// The surface the layer shows, if the client gave one.
    current: Cell<Option<usize>>,
}

// SAFETY: events arrive on XPC queues, but they are acted on only in blocks of the main queue,
// the only place that touches `layer` and `current`; IOSurfaces are thread-safe kernel objects.
unsafe impl Send for Shown {}
unsafe impl Sync for Shown {}

impl Shown {
    /// Queues the event's effect on the main thread, which AppKit insists on, in arrival order.
    fn on_event(self: &Arc<Self>, event: ServerEvent) {
        if event == ServerEvent::Disconnected {
            // The last frame stays up.
            return;
        }
        let shown = self.clone();
        let block = RcBlock::new(move || shown.apply(&event));
        // SAFETY: the block lives as long as the queue needs it (it is copied) and runs once.
        unsafe { NSOperationQueue::mainQueue().addOperationWithBlock(&block) };
    }

    fn apply(&self, event: &ServerEvent) {
        match *event {
            // A new client owns every surface, the one on screen included.
            ServerEvent::Connected => self.current.set(None),
            ServerEvent::Frame(surface) => {
                // SAFETY: an IOSurface is what a layer's contents take (as an object of its class).
                let contents = unsafe { &*(&*self.surfaces[surface] as *const IOSurfaceRef).cast::<AnyObject>() };
                CATransaction::begin();
                CATransaction::setDisableActions(true);
                unsafe { self.layer.setContents(Some(contents)) };
                CATransaction::commit();
                if let Some(previous) = self.current.replace(Some(surface)) {
                    self.server.get().expect("the server is set").release(previous);
                }
            }
            ServerEvent::Disconnected => {}
        }
    }
}

struct Input {
    keyboard: Keyboard,
    pointer: Pointer,
}

impl Input {
    /// Translates `event` into `out`; true if it is for the guest alone.
    fn handle(&mut self, event: &NSEvent, view: &NSView, out: &mut Vec<InputEvent>) -> bool {
        let location = || {
            // An event of this window has window coordinates; one without (a mouse move outside
            // the window, an event posted to the process) has screen coordinates.
            let window = view.window().expect("the view is in the window");
            let ours = event
                .window(MainThreadMarker::from(view))
                .is_some_and(|own| Retained::as_ptr(&own) == Retained::as_ptr(&window));
            let in_window = if ours {
                event.locationInWindow()
            } else {
                window.convertPointFromScreen(event.locationInWindow())
            };
            let point = view.convertPoint_fromView(in_window, None);
            let size = view.bounds().size;
            Location {
                x: point.x,
                y: point.y,
                width: size.width,
                height: size.height,
            }
        };
        let button = || event.buttonNumber() as usize;
        match event.r#type() {
            // The guest repeats keys itself.
            NSEventType::KeyDown | NSEventType::KeyUp if event.isARepeat() => {}
            NSEventType::KeyDown => self.keyboard.key(event.keyCode(), true, out),
            NSEventType::KeyUp => self.keyboard.key(event.keyCode(), false, out),
            NSEventType::FlagsChanged => self
                .keyboard
                .flags_changed(event.keyCode(), event.modifierFlags().0, out),
            NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown => {
                self.pointer.button(button(), true, location(), out);
            }
            NSEventType::LeftMouseUp | NSEventType::RightMouseUp | NSEventType::OtherMouseUp => {
                self.pointer.button(button(), false, location(), out);
            }
            NSEventType::MouseMoved
            | NSEventType::LeftMouseDragged
            | NSEventType::RightMouseDragged
            | NSEventType::OtherMouseDragged => self.pointer.moved(location(), out),
            NSEventType::ScrollWheel => self.pointer.scroll(
                event.scrollingDeltaX(),
                event.scrollingDeltaY(),
                event.hasPreciseScrollingDeltas(),
                location(),
                out,
            ),
            _ => {}
        }
        matches!(
            event.r#type(),
            NSEventType::KeyDown | NSEventType::KeyUp | NSEventType::FlagsChanged
        )
    }

    /// The window lost focus: its key-ups and button-ups will go elsewhere.
    fn release_all(&mut self, out: &mut Vec<InputEvent>) {
        self.keyboard.release_all(out);
        self.pointer.release_all(out);
    }
}

/// Shows the display of the VM that connects to the Mach service `service`, in a window; returns
/// when the application ends.
pub fn run(service: &str) -> Result<()> {
    let mtm = MainThreadMarker::new().context("the window must be made on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);

    // The window is this Mac's fullscreen area (below the notch) and the display its native pixels:
    // fullscreen shows the guest 1:1, and Hyprland runs at the screen's scale.
    let screen = NSScreen::screens(mtm).firstObject().context("no screen")?;
    let points = NSSize::new(
        screen.frame().size.width,
        screen.frame().size.height - screen.safeAreaInsets().top,
    );
    let scale = screen.backingScaleFactor();
    // SAFETY: the style and backing are valid values; `alloc` makes a window for init to fill.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            NSRect::new(NSPoint::ZERO, points),
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // We hold the window; AppKit must not also free it when it closes.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(ns_string!("tpd-linux"));
    window.setAcceptsMouseMovedEvents(true);
    window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenPrimary);
    let view = window.contentView().context("a window has a content view")?;
    view.setWantsLayer(true);
    let layer = view.layer().context("a layer-backed view has a layer")?;
    // The guest's desktop is opaque; the surfaces' alpha is whatever the guest's format left.
    layer.setOpaque(true);

    let config = DisplayConfig {
        width: (points.width * scale) as u32,
        height: (points.height * scale) as u32,
        dpi: DPI,
    };
    let surfaces = (0..SURFACES)
        .map(|_| bgra_surface(config.width, config.height))
        .collect::<Result<Vec<_>>>()?;
    let shown = Arc::new(Shown {
        surfaces: surfaces.clone(),
        layer,
        server: OnceLock::new(),
        current: Cell::new(None),
    });
    // Only the VM's own user may connect: the viewer is that user's.
    let uid = unsafe { libc::geteuid() };
    let server = Server::listen(service, uid, config, surfaces, {
        let shown = shown.clone();
        move |event| shown.on_event(event)
    })?;
    assert!(shown.server.set(server).is_ok(), "the server is set once");

    window.center();
    window.makeKeyAndOrderFront(None);
    app.activate();

    let input = Rc::new(RefCell::new(Input {
        keyboard: Keyboard::default(),
        pointer: Pointer::new(config.width, config.height),
    }));
    let send = {
        let shown = shown.clone();
        move |events: &[InputEvent]| {
            if !events.is_empty() {
                shown.server.get().expect("the server is set").input(events);
            }
        }
    };

    // A local monitor sees every event before AppKit dispatches it, including the key-ups of
    // Cmd-combinations that never reach a view and the Cmd-key equivalents that would otherwise
    // run menu commands: the guest gets every key, and no key means anything to the window.
    let monitor = RcBlock::new({
        let (input, view, send) = (input.clone(), view.clone(), send.clone());
        move |event: NonNull<NSEvent>| -> *mut NSEvent {
            let mut out = Vec::new();
            // SAFETY: AppKit passes a live event.
            let for_guest = input.borrow_mut().handle(unsafe { event.as_ref() }, &view, &mut out);
            send(&out);
            if for_guest { null_mut() } else { event.as_ptr() }
        }
    });
    let mask = NSEventMask::KeyDown
        | NSEventMask::KeyUp
        | NSEventMask::FlagsChanged
        | NSEventMask::LeftMouseDown
        | NSEventMask::LeftMouseUp
        | NSEventMask::LeftMouseDragged
        | NSEventMask::RightMouseDown
        | NSEventMask::RightMouseUp
        | NSEventMask::RightMouseDragged
        | NSEventMask::OtherMouseDown
        | NSEventMask::OtherMouseUp
        | NSEventMask::OtherMouseDragged
        | NSEventMask::MouseMoved
        | NSEventMask::ScrollWheel;
    // SAFETY: the handler returns the event or null, as the method wants. AppKit keeps the
    // monitor and its block for the life of the process.
    unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &monitor) };

    let center = NSNotificationCenter::defaultCenter();
    let resigned = RcBlock::new(move |_: NonNull<NSNotification>| {
        let mut out = Vec::new();
        input.borrow_mut().release_all(&mut out);
        send(&out);
    });
    // Closing the window is quitting: the viewer has nothing left to show.
    let closed = RcBlock::new(|_: NonNull<NSNotification>| std::process::exit(0));
    // SAFETY: the blocks run on the main thread (no queue) and live as long as the center keeps them.
    unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWindowDidResignKeyNotification),
            Some(&window),
            None,
            &resigned,
        );
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWindowWillCloseNotification),
            Some(&window),
            None,
            &closed,
        );
    }

    app.run();
    Ok(())
}
