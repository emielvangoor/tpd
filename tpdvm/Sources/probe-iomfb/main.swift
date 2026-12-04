import Foundation
import IOMFB
import IOSurface

// P1: put pixels on the display through IOMobileFramebuffer, without WindowServer's help.
// Usage: probe-iomfb [seconds] — swaps a CPU-painted moving test pattern onto layer 0 for
// `seconds` (default 10).

setvbuf(stdout, nil, _IOLBF, 0)

let seconds = CommandLine.arguments.count > 1 ? Double(CommandLine.arguments[1]) ?? 10 : 10

do {
    let framebuffer = try Framebuffer()
    let width = framebuffer.width
    print("display: \(framebuffer.serviceClass) \(width)x\(framebuffer.height)")
    let surface = try framebuffer.makeSurface()

    /// Diagonal magenta/green stripes with a white bar sweeping left to right: unmistakably not
    /// WindowServer content, and visibly animated when swaps reach the panel.
    func paint(frame: Int) {
        surface.lock(options: [], seed: nil)
        defer { surface.unlock(options: [], seed: nil) }
        let base = surface.baseAddress
        let barX = (frame * 24) % width
        for y in 0 ..< framebuffer.height {
            let row = base.advanced(by: y * surface.bytesPerRow).assumingMemoryBound(to: UInt32.self)
            for x in 0 ..< width {
                if abs(x - barX) < 40 {
                    row[x] = 0xFFFF_FFFF
                } else if ((x + y) / 120) % 2 == 0 {
                    row[x] = 0xFFFF_00FF // BGRA in memory: magenta
                } else {
                    row[x] = 0xFF00_C040 // green
                }
            }
        }
    }

    let deadline = Date().addingTimeInterval(seconds)
    var frame = 0
    while Date() < deadline {
        paint(frame: frame)
        try framebuffer.present(surface)
        frame += 1
        usleep(33_000)
    }
    print("swapped \(frame) frames")
} catch {
    print("\(error)")
    exit(1)
}
