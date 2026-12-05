//! `tpd-linux run --window`: the VM's display in a window of this process, input from the window.
//!
//! libkrun's `krun_start_enter` never returns, so the VM runs on a thread of its own and the main
//! thread, which AppKit insists on, runs the application. The guest renders the scanout and
//! libkrun's GPU worker blits it into the window's CAMetalLayer (display.rs); events in the window
//! go to the guest's virtio-input keyboard and pointer (input.rs).

use std::cell::RefCell;
use std::ptr::{NonNull, null_mut};
use std::rc::Rc;

use anyhow::{Context, Result};
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSEvent, NSEventMask, NSEventType, NSView,
    NSWindow, NSWindowDidResignKeyNotification, NSWindowStyleMask, NSWindowWillCloseNotification,
};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSPoint, NSRect, NSSize, ns_string};

use crate::display;
use crate::input::{Keyboard, Location, Pointer};
use crate::krun::Vm;

/// The content size in points, a Retina-sized desktop on any Mac.
const POINTS: (u32, u32) = (1440, 900);
/// The window's scale, so the scanout is 2880x1800 pixels and the guest's desktop runs at scale 2.
const SCALE: u32 = 2;
/// The density the guest is told: a Retina MacBook panel's, at which Hyprland (like macOS) picks
/// scale 2; at 192 dpi it picked 1.5.
const DPI: u32 = 220;

struct Input {
    keyboard: Keyboard,
    pointer: Pointer,
}

impl Input {
    /// Forwards `event` to the guest; true if it is for the guest alone.
    fn handle(&mut self, event: &NSEvent, view: &NSView) -> bool {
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
            NSEventType::KeyDown => self.keyboard.key(event.keyCode(), true),
            NSEventType::KeyUp => self.keyboard.key(event.keyCode(), false),
            NSEventType::FlagsChanged => self.keyboard.flags_changed(event.keyCode(), event.modifierFlags().0),
            NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown => {
                self.pointer.button(button(), true, location());
            }
            NSEventType::LeftMouseUp | NSEventType::RightMouseUp | NSEventType::OtherMouseUp => {
                self.pointer.button(button(), false, location());
            }
            NSEventType::MouseMoved
            | NSEventType::LeftMouseDragged
            | NSEventType::RightMouseDragged
            | NSEventType::OtherMouseDragged => self.pointer.moved(location()),
            NSEventType::ScrollWheel => self.pointer.scroll(
                event.scrollingDeltaX(),
                event.scrollingDeltaY(),
                event.hasPreciseScrollingDeltas(),
                location(),
            ),
            _ => {}
        }
        matches!(
            event.r#type(),
            NSEventType::KeyDown | NSEventType::KeyUp | NSEventType::FlagsChanged
        )
    }

    /// The window lost focus: its key-ups and button-ups will go elsewhere.
    fn release_all(&mut self) {
        self.keyboard.release_all();
        self.pointer.release_all();
    }
}

/// Shows `vm`'s display in a window and boots the VM; returns when the application ends.
pub fn run(vm: Vm) -> Result<()> {
    let mtm = MainThreadMarker::new().context("the window must be made on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);

    let (layer, backend) = display::new()?;
    vm.display(POINTS.0 * SCALE, POINTS.1 * SCALE, DPI, &backend)?;
    let input = Rc::new(RefCell::new(Input {
        keyboard: Keyboard::register(&vm)?,
        pointer: Pointer::register(&vm, POINTS.0 * SCALE, POINTS.1 * SCALE)?,
    }));

    // SAFETY: the style and backing are valid values; `alloc` makes a window for init to fill.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            NSRect::new(NSPoint::ZERO, NSSize::new(POINTS.0 as f64, POINTS.1 as f64)),
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // We hold the window; AppKit must not also free it when it closes.
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(ns_string!("tpd-linux"));
    window.setAcceptsMouseMovedEvents(true);
    let view = window.contentView().context("a window has a content view")?;
    layer.setContentsScale(window.backingScaleFactor());
    view.setLayer(Some(&layer));
    view.setWantsLayer(true);
    window.center();
    window.makeKeyAndOrderFront(None);
    app.activate();

    // A local monitor sees every event before AppKit dispatches it, including the key-ups of
    // Cmd-combinations that never reach a view and the Cmd-key equivalents that would otherwise
    // run menu commands: the guest gets every key, and no key means anything to the window.
    let monitor = RcBlock::new({
        let (input, view) = (input.clone(), view.clone());
        move |event: NonNull<NSEvent>| -> *mut NSEvent {
            // SAFETY: AppKit passes a live event.
            if input.borrow_mut().handle(unsafe { event.as_ref() }, &view) {
                null_mut()
            } else {
                event.as_ptr()
            }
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
    let resigned = RcBlock::new(move |_: NonNull<NSNotification>| input.borrow_mut().release_all());
    // Closing the window is quitting: the VM has no other way to stop than the process ending.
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

    // krun_start_enter runs the VMM on the calling thread: give it the main thread's stack size.
    std::thread::Builder::new()
        .name("vm".into())
        .stack_size(8 << 20)
        .spawn(move || {
            let Err(error) = vm.start();
            eprintln!("tpd-linux: {error:#}");
            std::process::exit(1)
        })?;
    app.run();
    Ok(())
}
