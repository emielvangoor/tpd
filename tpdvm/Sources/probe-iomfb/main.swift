import CoreGraphics
import IOKit
import Darwin
import Foundation
import IOSurface

// P1: put pixels on the display through IOMobileFramebuffer, without WindowServer's help.
// Usage: probe-iomfb [seconds] — swaps a moving test pattern onto layer 0 for `seconds` (default 10).
// Opens the first IOMobileFramebuffer service: GetMainDisplay skips displays flagged external,
// and the VM's AppleParavirtDisplay is one.

setvbuf(stdout, nil, _IOLBF, 0)

func check(_ what: String, _ kr: Int32) {
    print("\(what): \(kr == 0 ? "ok" : String(format: "0x%08x", UInt32(bitPattern: kr)))")
    if kr != 0 { exit(1) }
}

guard let framework = dlopen("/System/Library/PrivateFrameworks/IOMobileFramebuffer.framework/IOMobileFramebuffer", RTLD_NOW) else {
    print("dlopen: \(String(cString: dlerror()))")
    exit(1)
}

func symbol<T>(_ name: String, as _: T.Type) -> T {
    guard let address = dlsym(framework, name) else {
        print("dlsym \(name): missing")
        exit(1)
    }
    return unsafeBitCast(address, to: T.self)
}

// Signatures confirmed from the argument registers each exported trampoline leaves untouched.
let open = symbol("IOMobileFramebufferOpen", as: (@convention(c) (io_service_t, mach_port_t, UInt32, UnsafeMutablePointer<OpaquePointer?>) -> Int32).self)
let getDisplaySize = symbol("IOMobileFramebufferGetDisplaySize", as: (@convention(c) (OpaquePointer, UnsafeMutablePointer<CGSize>) -> Int32).self)
let swapBegin = symbol("IOMobileFramebufferSwapBegin", as: (@convention(c) (OpaquePointer, UnsafeMutablePointer<Int32>) -> Int32).self)
let swapSetLayer = symbol("IOMobileFramebufferSwapSetLayer", as: (@convention(c) (OpaquePointer, Int32, IOSurfaceRef, CGRect, CGRect, Int32) -> Int32).self)
let swapEnd = symbol("IOMobileFramebufferSwapEnd", as: (@convention(c) (OpaquePointer) -> Int32).self)

let seconds = CommandLine.arguments.count > 1 ? Double(CommandLine.arguments[1]) ?? 10 : 10

let service = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("IOMobileFramebuffer"))
guard service != 0 else {
    print("no IOMobileFramebuffer service")
    exit(1)
}
var className = [CChar](repeating: 0, count: 128)
IOObjectGetClass(service, &className)
print("service: \(String(cString: className))")
var display: OpaquePointer?
check("Open", open(service, mach_task_self_, 0, &display))
guard let fb = display else {
    print("Open returned no framebuffer")
    exit(1)
}
var size = CGSize.zero
check("GetDisplaySize", getDisplaySize(fb, &size))
let width = Int(size.width)
let height = Int(size.height)
print("display: \(width)x\(height)")

let bytesPerRow = (width * 4 + 63) & ~63
guard let surface = IOSurface(properties: [
    .width: width,
    .height: height,
    .bytesPerElement: 4,
    .bytesPerRow: bytesPerRow,
    .pixelFormat: 0x4247_5241, // 'BGRA'
]) else {
    print("IOSurface creation failed")
    exit(1)
}
print("surface: id \(IOSurfaceGetID(unsafeBitCast(surface, to: IOSurfaceRef.self))), \(bytesPerRow) bytes/row")

/// Diagonal magenta/green stripes with a white bar sweeping left to right: unmistakably not
/// WindowServer content, and visibly animated when swaps reach the panel.
func paint(frame: Int) {
    surface.lock(options: [], seed: nil)
    defer { surface.unlock(options: [], seed: nil) }
    let base = surface.baseAddress
    let barX = (frame * 24) % width
    for y in 0 ..< height {
        let row = base.advanced(by: y * bytesPerRow).assumingMemoryBound(to: UInt32.self)
        for x in 0 ..< width {
            let pixel: UInt32
            if abs(x - barX) < 40 {
                pixel = 0xFFFF_FFFF
            } else if ((x + y) / 120) % 2 == 0 {
                pixel = 0xFFFF_00FF // BGRA little-endian: A=FF R=FF G=00 B=FF, magenta
            } else {
                pixel = 0xFF00_C040 // green
            }
            row[x] = pixel
        }
    }
}

let rect = CGRect(x: 0, y: 0, width: width, height: height)
let deadline = Date().addingTimeInterval(seconds)
var frame = 0
var failures = 0
while Date() < deadline {
    paint(frame: frame)
    var token: Int32 = 0
    let begin = swapBegin(fb, &token)
    let layer = begin == 0 ? swapSetLayer(fb, 0, unsafeBitCast(surface, to: IOSurfaceRef.self), rect, rect, 0) : begin
    let end = begin == 0 && layer == 0 ? swapEnd(fb) : layer
    if frame == 0 || end != 0 {
        print(String(format: "frame %d: token %d begin 0x%08x setLayer 0x%08x end 0x%08x", frame, token, UInt32(bitPattern: begin), UInt32(bitPattern: layer), UInt32(bitPattern: end)))
    }
    if end != 0 { failures += 1 }
    if failures >= 5 {
        print("giving up after 5 failed swaps")
        exit(1)
    }
    frame += 1
    usleep(33_000)
}
print("swapped \(frame) frames, \(failures) failures")
