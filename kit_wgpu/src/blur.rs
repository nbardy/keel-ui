//! Dual-Kawase backdrop blur for `Draw::BackdropBlur` (frosted glass).
//!
//! # Chain
//! `n` downsample passes take the backdrop to pyramid levels `1/2 .. 1/2^n`. Then `n - 1` tent upsample passes come
//! back up to `1/2`, writing into the down levels, which are no longer read. The `1/2` level is the blurred backdrop.
//! A glass item composites it through the textured pipeline: a screen-mapped UV and the rounded-rect mask that
//! `tex.wgsl` already applies to images. The pyramid is `Rgba16Float` in linear light, with no banding on smooth
//! skies.
//!
//! # Strength (the theory the `blur_sigma` test checks)
//! Per axis, in backdrop px², with `d` the tap offset in source texels:
//! * down from level `L`: centre weight 1/2 (bilinear 2x2 box, var 1/4) plus 4 diagonals of 1/8 at ±d
//!   -> `4^L (d²/2 + 1/4)`;
//! * up from level `L+1`: axial taps 1/12 at ±2d, diagonals 2/12 at ±d, bilinear tent (var 1/6)
//!   -> `4^(L+1) (4d²/3 + 1/6)`;
//! * the final bilinear magnification of the 1/2 level: `4 / 6`.
//!
//! The sum is `a(n) d² + b(n)`. For a requested Gaussian sigma, the chain uses the shallowest depth whose offset
//! stays at or under 1.5 texels; wider taps start to ring. Example: sigma 12 px gives 3 levels, d ≈ 1.03.
//!
//! # Cost
//! Nothing (no shaders, textures or passes) until a frame has a glass item over a backdrop. After that, each
//! distinct strength costs `2n - 1` passes at 1/4 of the backdrop's pixels or less (≈ 0.33 of one full-res pass).
//! Chains are cached per strength and dropped after 120 frames unused.
use crate::color::Output;
use crate::gpu::Gpu;
use std::collections::HashMap;
use wgpu::util::DeviceExt;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const MAX_LEVELS: u8 = 7;
/// Kawase taps further apart than this (source texels) visibly ring; the chain deepens instead.
const MAX_OFFSET: f64 = 1.5;
/// Past the deepest level the backdrop allows, the offset grows up to this.
const CAP_OFFSET: f64 = 3.0;
/// Offset quantum (1/64 texel): nearby radii share a chain.
const OFFSET_STEPS: f64 = 64.0;
const EVICT_AFTER: u64 = 120;
const PASS_BYTES: u64 = 16;
const DECODE_INPUT: u32 = 1;
const ENCODE_OUTPUT: u32 = 2;

/// One blur strength: pyramid depth and quantised Kawase tap offset.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub(crate) struct BlurKey {
    levels: u8,
    offset: u16,
}

fn a(n: u8) -> f64 {
    let down: f64 = (0..n).map(|l| 4f64.powi(l.into()) / 2.0).sum();
    let up: f64 = (1..n)
        .map(|l| 4f64.powi(i32::from(l) + 1) * 4.0 / 3.0)
        .sum();
    down + up
}

fn b(n: u8) -> f64 {
    let down: f64 = (0..n).map(|l| 4f64.powi(l.into()) / 4.0).sum();
    let up: f64 = (1..n).map(|l| 4f64.powi(i32::from(l) + 1) / 6.0).sum();
    down + up + 4.0 / 6.0
}

/// Deepest level whose shorter side is still at least 2 px.
fn deepest(size: (u32, u32)) -> u8 {
    let short = size.0.min(size.1);
    (1..=MAX_LEVELS)
        .take_while(|&n| short >> n >= 2)
        .last()
        .unwrap_or(1)
}

impl BlurKey {
    /// `sigma` in backdrop px; `size` is the backdrop's.
    pub fn new(sigma: f64, size: (u32, u32)) -> Self {
        let deepest = deepest(size);
        let offset = |n: u8| ((sigma * sigma - b(n)) / a(n)).max(0.0).sqrt();
        let levels = (1..=deepest)
            .find(|&n| offset(n) <= MAX_OFFSET)
            .unwrap_or(deepest);
        let d = offset(levels).min(CAP_OFFSET);
        Self {
            levels,
            offset: (d * OFFSET_STEPS).round() as u16,
        }
    }
    fn offset(self) -> f32 {
        (f64::from(self.offset) / OFFSET_STEPS) as f32
    }
    /// The Gaussian sigma (backdrop px) this chain approximates, by the model in the module docs.
    #[cfg(test)]
    pub fn sigma(self) -> f64 {
        let d = f64::from(self.offset());
        (a(self.levels) * d * d + b(self.levels)).sqrt()
    }
}

/// The backdrop a frame's chains read, classified at the crate boundary (`WgpuUi::render_over`).
pub(crate) struct Source<'a> {
    pub view: &'a wgpu::TextureView,
    pub format: wgpu::TextureFormat,
    pub size: (u32, u32),
}

struct Pipes {
    layout: wgpu::BindGroupLayout,
    down: wgpu::RenderPipeline,
    up: wgpu::RenderPipeline,
    linear: wgpu::Sampler,
}

impl Pipes {
    fn new(gpu: &Gpu) -> Self {
        let device = &gpu.device;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kit blur"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/blur.wgsl").into()),
        });
        let fragment = wgpu::ShaderStages::FRAGMENT;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kit blur"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: fragment,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(PASS_BYTES),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: fragment,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: fragment,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("kit blur"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipe = |entry: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("kit blur"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: FORMAT,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        Self {
            down: pipe("down"),
            up: pipe("up"),
            layout,
            linear: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("kit blur"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
        }
    }
}

/// Pyramid levels 1..=n (index 0 is 1/2) and the composite binding of level 1.
struct Chain {
    levels: Vec<(wgpu::TextureView, (u32, u32))>,
    output: wgpu::BindGroup,
    used: u64,
}

fn level_size(size: (u32, u32), level: u8) -> (u32, u32) {
    ((size.0 >> level).max(1), (size.1 >> level).max(1))
}

impl Chain {
    fn new(gpu: &Gpu, pipes: &Pipes, key: BlurKey, size: (u32, u32)) -> Self {
        let levels: Vec<_> = (1..=key.levels)
            .map(|l| {
                let (w, h) = level_size(size, l);
                let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("kit blur level"),
                    size: wgpu::Extent3d {
                        width: w,
                        height: h,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                });
                (texture.create_view(&Default::default()), (w, h))
            })
            .collect();
        Self {
            output: gpu.texture_bind_group(&levels[0].0, &pipes.linear),
            levels,
            used: 0,
        }
    }
}

/// One recorded pass: source view and size, destination level index, pipeline, flags.
struct Pass<'a> {
    src: &'a wgpu::TextureView,
    src_size: (u32, u32),
    dst: &'a wgpu::TextureView,
    up: bool,
    offset: f32,
    flags: u32,
}

#[derive(Default)]
pub(crate) struct Blurs {
    /// Built on the first frame that blurs.
    pipes: Option<Pipes>,
    /// Backdrop size the cached chains were built for.
    size: (u32, u32),
    chains: HashMap<BlurKey, Chain>,
}

impl Blurs {
    /// Records the chain of every key into `encoder`, reading `source`. Returns (passes, draw calls); no keys, no work.
    pub fn record(
        &mut self,
        gpu: &Gpu,
        encoder: &mut wgpu::CommandEncoder,
        source: &Source<'_>,
        keys: &[BlurKey],
        out: Output,
        generation: u64,
    ) -> u32 {
        self.chains
            .retain(|_, c| c.used + EVICT_AFTER >= generation);
        if keys.is_empty() {
            return 0;
        }
        if self.size != source.size {
            self.size = source.size;
            self.chains.clear();
        }
        let pipes = self.pipes.get_or_insert_with(|| Pipes::new(gpu));
        for &key in keys {
            self.chains
                .entry(key)
                .or_insert_with(|| Chain::new(gpu, pipes, key, source.size))
                .used = generation;
        }
        // The pyramid is linear. A non-sRGB backdrop holds the target's blending space, which is encoded for a Raw
        // target; the composite must land in that same space (an sRGB view decodes on read, re-encodes on write).
        let decode = match (source.format.is_srgb(), out) {
            (false, Output::Raw) => DECODE_INPUT,
            (true, _) | (false, Output::Srgb) => 0,
        };
        let encode = match out {
            Output::Raw => ENCODE_OUTPUT,
            Output::Srgb => 0,
        };
        let mut passes = Vec::new();
        for key in keys {
            let chain = &self.chains[key];
            let n = chain.levels.len();
            let first = passes.len();
            for l in 0..n {
                let (src, src_size) = match l {
                    0 => (source.view, source.size),
                    _ => (&chain.levels[l - 1].0, chain.levels[l - 1].1),
                };
                passes.push(Pass {
                    src,
                    src_size,
                    dst: &chain.levels[l].0,
                    up: false,
                    offset: key.offset(),
                    flags: 0,
                });
            }
            for l in (1..n).rev() {
                passes.push(Pass {
                    src: &chain.levels[l].0,
                    src_size: chain.levels[l].1,
                    dst: &chain.levels[l - 1].0,
                    up: true,
                    offset: key.offset(),
                    flags: 0,
                });
            }
            passes[first].flags |= decode;
            if let Some(last) = passes.last_mut() {
                last.flags |= encode;
            }
        }
        // Uniforms live in a fresh buffer per render: several renders may share one submission.
        let stride =
            u64::from(gpu.device.limits().min_uniform_buffer_offset_alignment).max(PASS_BYTES);
        let mut bytes = vec![0u8; stride as usize * passes.len()];
        for (p, chunk) in passes.iter().zip(bytes.chunks_exact_mut(stride as usize)) {
            let words = [
                (1.0 / p.src_size.0 as f32).to_bits(),
                (1.0 / p.src_size.1 as f32).to_bits(),
                p.offset.to_bits(),
                p.flags,
            ];
            for (dst, w) in chunk
                .iter_mut()
                .zip(words.iter().flat_map(|w| w.to_le_bytes()))
            {
                *dst = w;
            }
        }
        let uniforms = gpu
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("kit blur passes"),
                contents: &bytes,
                usage: wgpu::BufferUsages::UNIFORM,
            });
        for (i, p) in passes.iter().enumerate() {
            let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("kit blur"),
                layout: &pipes.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &uniforms,
                            offset: i as u64 * stride,
                            size: wgpu::BufferSize::new(PASS_BYTES),
                        }),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(p.src),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&pipes.linear),
                    },
                ],
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("kit blur"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: p.dst,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        // The triangle covers every texel; a clear is free on tilers (DontCare needs unsafe).
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(if p.up { &pipes.up } else { &pipes.down });
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        passes.len() as u32
    }

    /// The blurred backdrop of `key`, bound for the textured pipeline. The planner only emits keys it recorded.
    pub fn bind(&self, key: BlurKey) -> &wgpu::BindGroup {
        &self
            .chains
            .get(&key)
            .expect("blur chain recorded this frame")
            .output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The worked example in the module docs: sigma 12 px needs 3 levels at d ≈ 1.03, and the quantised chain still
    /// models sigma 12 to within the 1/64-texel offset step.
    #[test]
    fn strength_picks_shallowest_depth() {
        let k = BlurKey::new(12.0, (1920, 1080));
        assert_eq!(k.levels, 3);
        assert!((k.offset() - 1.03).abs() < 0.02, "{k:?}");
        assert!((k.sigma() - 12.0).abs() < 0.1, "{}", k.sigma());
        // Larger radii deepen the pyramid rather than spreading the taps.
        // Below ~2.2 px even a 2-level chain at zero offset overshoots: small radii get that floor.
        assert!(BlurKey::new(2.0, (1920, 1080)).sigma() < 2.2);
        for sigma in [6.0, 24.0, 48.0, 96.0] {
            let k = BlurKey::new(sigma, (1920, 1080));
            assert!(k.offset() <= MAX_OFFSET as f32, "{sigma}: {k:?}");
            assert!(
                (k.sigma() - sigma).abs() / sigma < 0.02,
                "{sigma}: {}",
                k.sigma()
            );
        }
        // A tiny backdrop caps the depth: the shorter side 16 allows 3 levels (16 >> 3 = 2).
        assert_eq!(BlurKey::new(200.0, (64, 16)).levels, 3);
        assert_eq!(BlurKey::new(0.0, (1, 1)).levels, 1);
    }
}
