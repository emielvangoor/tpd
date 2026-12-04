import Foundation
import IOMFB
import IOSurface
import Metal

// P2: Metal rendering into IOSurfaces from a launchd daemon (or its children), presented through
// IOMobileFramebuffer. Usage: probe-metal [seconds] (default 10).
// Exit status: 0 rendered and presented; 2 no Metal device (read the sandbox denies in `log show`);
// 1 any other failure.

setvbuf(stdout, nil, _IOLBF, 0)

let seconds = CommandLine.arguments.count > 1 ? Double(CommandLine.arguments[1]) ?? 10 : 10

let shaderSource = """
#include <metal_stdlib>
using namespace metal;

struct Vertex { float4 position [[position]]; };

vertex Vertex vmain(uint id [[vertex_id]]) {
    float2 p = float2((id << 1) & 2, id & 2);
    Vertex v;
    v.position = float4(p * 2 - 1, 0, 1);
    return v;
}

fragment float4 fmain(Vertex in [[stage_in]], constant float &t [[buffer(0)]], constant float2 &size [[buffer(1)]]) {
    float2 px = in.position.xy;
    // Read-back marker: an exact colour in the top-left corner.
    if (px.x < 100 && px.y < 100) return float4(32.0 / 255, 64.0 / 255, 128.0 / 255, 1);
    float2 c = (px - size * 0.5) / size.y;
    float r = length(c);
    float a = atan2(c.y, c.x);
    float rings = step(0.5, fract(r * 8 - t * 0.5 + 0.25 * sin(a * 3 + t)));
    return mix(float4(1, 0.45, 0.05, 1), float4(0.05, 0.25, 0.9, 1), rings);
}
"""

/// BGRA bytes the marker colour must have in memory.
let markerBGRA: [UInt8] = [128, 64, 32, 255]

do {
    let devices = MTLCopyAllDevices()
    print("MTLCopyAllDevices: \(devices.map(\.name))")
    print("MTLCreateSystemDefaultDevice: \(MTLCreateSystemDefaultDevice()?.name ?? "nil")")
    guard let device = devices.first else {
        print("no Metal device")
        exit(2)
    }
    guard let queue = device.makeCommandQueue() else { throw Framebuffer.Failure(description: "makeCommandQueue failed") }

    let compileStart = Date()
    let library = try device.makeLibrary(source: shaderSource, options: nil)
    let pipelineDescriptor = MTLRenderPipelineDescriptor()
    pipelineDescriptor.vertexFunction = library.makeFunction(name: "vmain")
    pipelineDescriptor.fragmentFunction = library.makeFunction(name: "fmain")
    pipelineDescriptor.colorAttachments[0].pixelFormat = .bgra8Unorm
    let pipeline = try device.makeRenderPipelineState(descriptor: pipelineDescriptor)
    print(String(format: "shader compile + pipeline: %.0f ms", Date().timeIntervalSince(compileStart) * 1000))

    let framebuffer = try Framebuffer()
    print("display: \(framebuffer.serviceClass) \(framebuffer.width)x\(framebuffer.height)")

    let textureDescriptor = MTLTextureDescriptor.texture2DDescriptor(
        pixelFormat: .bgra8Unorm, width: framebuffer.width, height: framebuffer.height, mipmapped: false
    )
    textureDescriptor.usage = [.renderTarget, .shaderRead]
    textureDescriptor.storageMode = .shared
    let buffers: [(surface: IOSurface, texture: MTLTexture)] = try (0 ..< 2).map { _ in
        let surface = try framebuffer.makeSurface()
        guard let texture = device.makeTexture(descriptor: textureDescriptor, iosurface: unsafeBitCast(surface, to: IOSurfaceRef.self), plane: 0) else {
            throw Framebuffer.Failure(description: "makeTexture(iosurface:) failed")
        }
        return (surface, texture)
    }

    var size = SIMD2<Float>(Float(framebuffer.width), Float(framebuffer.height))
    let start = Date()
    let deadline = start.addingTimeInterval(seconds)
    var frame = 0
    var gpuSeconds = 0.0
    var presentSeconds = 0.0
    while Date() < deadline {
        let target = buffers[frame % 2]
        let pass = MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture = target.texture
        pass.colorAttachments[0].loadAction = .dontCare
        pass.colorAttachments[0].storeAction = .store
        guard let commands = queue.makeCommandBuffer(),
              let encoder = commands.makeRenderCommandEncoder(descriptor: pass)
        else { throw Framebuffer.Failure(description: "command encoding failed") }
        var t = Float(Date().timeIntervalSince(start))
        encoder.setRenderPipelineState(pipeline)
        encoder.setFragmentBytes(&t, length: MemoryLayout<Float>.size, index: 0)
        encoder.setFragmentBytes(&size, length: MemoryLayout<SIMD2<Float>>.size, index: 1)
        encoder.drawPrimitives(type: .triangle, vertexStart: 0, vertexCount: 3)
        encoder.endEncoding()
        commands.commit()
        commands.waitUntilCompleted()
        if let error = commands.error { throw error }
        gpuSeconds += commands.gpuEndTime - commands.gpuStartTime

        if frame == 0 {
            target.surface.lock(options: .readOnly, seed: nil)
            let pixel = target.surface.baseAddress.advanced(by: 10 * target.surface.bytesPerRow + 10 * 4)
            let bytes = (0 ..< 4).map { pixel.load(fromByteOffset: $0, as: UInt8.self) }
            target.surface.unlock(options: .readOnly, seed: nil)
            print("read-back marker: \(bytes) (expected \(markerBGRA)) \(bytes == markerBGRA ? "ok" : "MISMATCH")")
            guard bytes == markerBGRA else { exit(1) }
        }

        let presentStart = Date()
        try framebuffer.present(target.surface)
        presentSeconds += Date().timeIntervalSince(presentStart)
        frame += 1
    }
    let elapsed = Date().timeIntervalSince(start)
    print(String(format: "%d frames in %.1f s: %.1f fps, GPU %.2f ms/frame, present %.2f ms/frame",
                 frame, elapsed, Double(frame) / elapsed, gpuSeconds / Double(frame) * 1000, presentSeconds / Double(frame) * 1000))
} catch {
    print("\(error)")
    exit(1)
}
