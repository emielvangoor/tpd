//! Metal renderer: composites client textures into display-sized IOSurfaces (docs/probes/p2-metal.md).

use std::ffi::c_void;
use std::ptr::NonNull;

use anyhow::{Context, Result, anyhow};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_core_foundation::CFRetained;
use objc2_foundation::NSString;
use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLBlendFactor, MTLClearColor, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLCreateSystemDefaultDevice,
    MTLDevice, MTLLibrary, MTLLoadAction, MTLOrigin, MTLPixelFormat, MTLPrimitiveType, MTLRegion,
    MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor, MTLRenderPipelineState, MTLSize,
    MTLStorageMode, MTLStoreAction, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};

use crate::iomfb::Framebuffer;

const SHADERS: &str = r#"
#include <metal_stdlib>
using namespace metal;

// rect: destination x, y, width, height in display pixels (y down); uv: source x, y, width, height
// as fractions of the texture.
struct Quad { float4 rect; float4 uv; float2 viewport; };
struct Varyings { float4 position [[position]]; float2 uv; };

vertex Varyings quad_vertex(uint id [[vertex_id]], constant Quad &quad [[buffer(0)]]) {
    float2 corner = float2(id & 1, id >> 1);           // triangle strip: (0,0) (1,0) (0,1) (1,1)
    float2 pixel = quad.rect.xy + corner * quad.rect.zw;
    Varyings out;
    out.position = float4(pixel.x / quad.viewport.x * 2 - 1, 1 - pixel.y / quad.viewport.y * 2, 0, 1);
    out.uv = quad.uv.xy + corner * quad.uv.zw;
    return out;
}

fragment float4 quad_fragment(Varyings in [[stage_in]], texture2d<float> image [[texture(0)]],
                              constant uint &opaque [[buffer(0)]]) {
    // Linear filtering: exact at 1:1, smooth when scale-1 clients are drawn at the output scale.
    constexpr sampler linear(filter::linear, address::clamp_to_edge);
    float4 color = image.sample(linear, in.uv);
    return opaque ? float4(color.rgb, 1) : color;         // wl_shm ARGB is premultiplied
}
"#;

type Device = ProtocolObject<dyn MTLDevice>;
type MetalTexture = ProtocolObject<dyn MTLTexture>;

/// A client buffer's pixels on the GPU.
pub struct Texture {
    texture: Retained<MetalTexture>,
    pub width: usize,
    pub height: usize,
    /// XRGB: ignore the alpha byte.
    pub opaque: bool,
}

/// A texture drawn into a rectangle of the display.
pub struct Placement<'a> {
    pub texture: &'a Texture,
    /// Destination x, y, width, height in display pixels.
    pub dst: [f32; 4],
    /// Source x, y, width, height as fractions of the texture (`FULL` for all of it).
    pub src: [f32; 4],
}

impl Placement<'_> {
    pub const FULL: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
}

struct Target {
    surface: CFRetained<IOSurfaceRef>,
    texture: Retained<MetalTexture>,
}

pub struct Renderer {
    device: Retained<Device>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    targets: Vec<Target>,
    next_target: usize,
    width: usize,
    height: usize,
}

impl Renderer {
    pub fn new(framebuffer: &Framebuffer) -> Result<Self> {
        let device = MTLCreateSystemDefaultDevice().context("no Metal device")?;
        let queue = device.newCommandQueue().context("newCommandQueue failed")?;
        let library = device
            .newLibraryWithSource_options_error(&NSString::from_str(SHADERS), None)
            .map_err(|e| anyhow!("shader compile: {}", e.localizedDescription()))?;
        let function = |name: &str| {
            library
                .newFunctionWithName(&NSString::from_str(name))
                .with_context(|| format!("missing shader {name}"))
        };

        let descriptor = MTLRenderPipelineDescriptor::new();
        descriptor.setVertexFunction(Some(&*function("quad_vertex")?));
        descriptor.setFragmentFunction(Some(&*function("quad_fragment")?));
        let attachment = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
        attachment.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        attachment.setBlendingEnabled(true);
        attachment.setSourceRGBBlendFactor(MTLBlendFactor::One);
        attachment.setSourceAlphaBlendFactor(MTLBlendFactor::One);
        attachment.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        attachment.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
        let pipeline = device
            .newRenderPipelineStateWithDescriptor_error(&descriptor)
            .map_err(|e| anyhow!("render pipeline: {}", e.localizedDescription()))?;

        let (width, height) = (framebuffer.width, framebuffer.height);
        let target_descriptor = texture_descriptor(width, height, MTLTextureUsage::RenderTarget);
        let targets = (0..2)
            .map(|_| {
                let surface = framebuffer.make_surface()?;
                let texture = device
                    .newTextureWithDescriptor_iosurface_plane(&target_descriptor, &surface, 0)
                    .context("newTextureWithDescriptor:iosurface: failed")?;
                Ok(Target { surface, texture })
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(Self {
            device,
            queue,
            pipeline,
            targets,
            next_target: 0,
            width,
            height,
        })
    }

    /// Copies BGRA pixels (wl_shm ARGB8888/XRGB8888 in memory) into `reuse` when its size matches,
    /// else into a new texture.
    pub fn upload(
        &self,
        reuse: Option<Texture>,
        pixels: &[u8],
        width: usize,
        height: usize,
        stride: usize,
        opaque: bool,
    ) -> Result<Texture> {
        assert!(stride >= width * 4 && pixels.len() >= stride * height.saturating_sub(1) + width * 4);
        let mut texture = match reuse {
            Some(existing) if existing.width == width && existing.height == height => existing,
            _ => Texture {
                texture: self
                    .device
                    .newTextureWithDescriptor(&texture_descriptor(width, height, MTLTextureUsage::ShaderRead))
                    .context("newTextureWithDescriptor failed")?,
                width,
                height,
                opaque,
            },
        };
        texture.opaque = opaque;
        let region = MTLRegion {
            origin: MTLOrigin { x: 0, y: 0, z: 0 },
            size: MTLSize {
                width,
                height,
                depth: 1,
            },
        };
        let bytes = NonNull::new(pixels.as_ptr() as *mut c_void).expect("slice pointer is non-null");
        unsafe {
            texture
                .texture
                .replaceRegion_mipmapLevel_withBytes_bytesPerRow(region, 0, bytes, stride)
        };
        Ok(texture)
    }

    /// A new texture from tightly packed premultiplied BGRA pixels (compositor-drawn sprites).
    pub fn upload_rgba(&self, pixels: &[u8], width: usize, height: usize) -> Result<Texture> {
        self.upload(None, pixels, width, height, width * 4, false)
    }

    /// Draws `placements` in order over `background` and returns the surface to present.
    pub fn render(&mut self, background: [f64; 4], placements: &[Placement]) -> Result<&IOSurfaceRef> {
        let target = &self.targets[self.next_target];
        self.next_target = (self.next_target + 1) % self.targets.len();

        let pass = MTLRenderPassDescriptor::new();
        let attachment = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        attachment.setTexture(Some(&target.texture));
        attachment.setLoadAction(MTLLoadAction::Clear);
        attachment.setStoreAction(MTLStoreAction::Store);
        let [red, green, blue, alpha] = background;
        attachment.setClearColor(MTLClearColor {
            red,
            green,
            blue,
            alpha,
        });

        let commands = self.queue.commandBuffer().context("commandBuffer failed")?;
        let encoder = commands
            .renderCommandEncoderWithDescriptor(&pass)
            .context("render encoder failed")?;
        encoder.setRenderPipelineState(&self.pipeline);
        let viewport = [self.width as f32, self.height as f32];
        for placement in placements {
            let texture = placement.texture;
            // Matches `struct Quad`: float4 rect, float4 uv, float2 viewport (+ padding to 48 bytes).
            let [x, y, w, h] = placement.dst;
            let [u, v, uw, vh] = placement.src;
            let quad: [f32; 12] = [x, y, w, h, u, v, uw, vh, viewport[0], viewport[1], 0.0, 0.0];
            let opaque = u32::from(texture.opaque);
            unsafe {
                encoder.setVertexBytes_length_atIndex(NonNull::from(&quad).cast(), size_of_val(&quad), 0);
                encoder.setFragmentBytes_length_atIndex(NonNull::from(&opaque).cast(), size_of_val(&opaque), 0);
                encoder.setFragmentTexture_atIndex(Some(&texture.texture), 0);
                encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::TriangleStrip, 0, 4);
            }
        }
        encoder.endEncoding();
        commands.commit();
        commands.waitUntilCompleted();
        if let Some(error) = commands.error() {
            return Err(anyhow!("GPU frame failed: {}", error.localizedDescription()));
        }
        Ok(&target.surface)
    }
}

fn texture_descriptor(width: usize, height: usize, usage: MTLTextureUsage) -> Retained<MTLTextureDescriptor> {
    let descriptor = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            MTLPixelFormat::BGRA8Unorm,
            width,
            height,
            false,
        )
    };
    descriptor.setUsage(usage);
    descriptor.setStorageMode(MTLStorageMode::Shared);
    descriptor
}
