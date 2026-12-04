import CoreGraphics
import Darwin
import Foundation
import IOKit
import IOSurface

/// The display through the private IOMobileFramebuffer framework (see docs/probes/p1-iomfb.md).
/// Opens the first `IOMobileFramebuffer` service directly: `IOMobileFramebufferGetMainDisplay`
/// skips displays flagged external, and the VM's `AppleParavirtDisplay` is one.
public final class Framebuffer {
    public struct Failure: Error, CustomStringConvertible {
        public let description: String
        public init(description: String) { self.description = description }
    }

    // Signatures confirmed from the argument registers each exported trampoline leaves untouched.
    private typealias OpenFn = @convention(c) (io_service_t, mach_port_t, UInt32, UnsafeMutablePointer<OpaquePointer?>) -> Int32
    private typealias GetDisplaySizeFn = @convention(c) (OpaquePointer, UnsafeMutablePointer<CGSize>) -> Int32
    private typealias SwapBeginFn = @convention(c) (OpaquePointer, UnsafeMutablePointer<Int32>) -> Int32
    private typealias SwapSetLayerFn = @convention(c) (OpaquePointer, Int32, IOSurfaceRef, CGRect, CGRect, Int32) -> Int32
    private typealias SwapEndFn = @convention(c) (OpaquePointer) -> Int32

    private let swapBegin: SwapBeginFn
    private let swapSetLayer: SwapSetLayerFn
    private let swapEnd: SwapEndFn
    private let handle: OpaquePointer

    public let serviceClass: String
    public let width: Int
    public let height: Int

    public init() throws {
        guard let framework = dlopen("/System/Library/PrivateFrameworks/IOMobileFramebuffer.framework/IOMobileFramebuffer", RTLD_NOW) else {
            throw Failure(description: "dlopen IOMobileFramebuffer: \(String(cString: dlerror()))")
        }
        func symbol<T>(_ name: String, as _: T.Type) throws -> T {
            guard let address = dlsym(framework, name) else { throw Failure(description: "dlsym \(name): missing") }
            return unsafeBitCast(address, to: T.self)
        }
        let open = try symbol("IOMobileFramebufferOpen", as: OpenFn.self)
        let getDisplaySize = try symbol("IOMobileFramebufferGetDisplaySize", as: GetDisplaySizeFn.self)
        swapBegin = try symbol("IOMobileFramebufferSwapBegin", as: SwapBeginFn.self)
        swapSetLayer = try symbol("IOMobileFramebufferSwapSetLayer", as: SwapSetLayerFn.self)
        swapEnd = try symbol("IOMobileFramebufferSwapEnd", as: SwapEndFn.self)

        let service = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("IOMobileFramebuffer"))
        guard service != 0 else { throw Failure(description: "no IOMobileFramebuffer service") }
        defer { IOObjectRelease(service) }
        var className = [CChar](repeating: 0, count: 128)
        IOObjectGetClass(service, &className)
        serviceClass = String(cString: className)

        var display: OpaquePointer?
        try Framebuffer.check("IOMobileFramebufferOpen", open(service, mach_task_self_, 0, &display))
        guard let display else { throw Failure(description: "IOMobileFramebufferOpen returned no framebuffer") }
        handle = display
        var size = CGSize.zero
        try Framebuffer.check("IOMobileFramebufferGetDisplaySize", getDisplaySize(display, &size))
        width = Int(size.width)
        height = Int(size.height)
    }

    private static func check(_ what: String, _ kr: Int32) throws {
        guard kr == 0 else { throw Failure(description: String(format: "%@: 0x%08x", what, UInt32(bitPattern: kr))) }
    }

    /// A display-sized BGRA surface, usable as a swap source and as a Metal texture backing.
    public func makeSurface() throws -> IOSurface {
        let bytesPerRow = (width * 4 + 63) & ~63
        guard let surface = IOSurface(properties: [
            .width: width,
            .height: height,
            .bytesPerElement: 4,
            .bytesPerRow: bytesPerRow,
            .pixelFormat: 0x4247_5241, // 'BGRA'
        ]) else {
            throw Failure(description: "IOSurface creation failed")
        }
        return surface
    }

    /// Puts `surface` full-screen on layer 0.
    public func present(_ surface: IOSurface) throws {
        let rect = CGRect(x: 0, y: 0, width: width, height: height)
        var token: Int32 = 0
        try Framebuffer.check("SwapBegin", swapBegin(handle, &token))
        try Framebuffer.check("SwapSetLayer", swapSetLayer(handle, 0, unsafeBitCast(surface, to: IOSurfaceRef.self), rect, rect, 0))
        try Framebuffer.check("SwapEnd", swapEnd(handle))
    }
}
