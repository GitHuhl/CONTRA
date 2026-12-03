//! Lazy-initialized N-shape GPU weld pass (`weld_n.wgsl`).
//!
//! Pipeline compilation is strictly deferred until the first [`WeldNPass::render`]
//! call via `Arc<Mutex<Option<Arc<WeldNPipeline>>>>`, so applications and plugins
//! that only use `<= 3` welded shapes (or no welds at all) pay 0 ms startup cost.

use super::{EffectStats, Error, gate};
use morf_weld::analytic::ANALYTIC_SOURCES;
use morf_weld::pack_n::{
    PackedWeldN, WELD_N_SOURCE_BYTES, WELD_N_TEXELS_PER_SOURCE, WELD_N_UNIFORM_BYTES,
};
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex, PoisonError};

/// Environment variable that overrides [`WeldBackend`] selection at pool creation.
pub const WELD_BACKEND_ENV: &str = "MORF_WELD_BACKEND";

/// Selects which GPU shader backend [`WeldTextures`](super::WeldTextures) dispatches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WeldBackend {
    /// Keep `<= 3` shapes on legacy `weld.wgsl` (preserving existing pixel-parity
    /// tests), and dispatch `weld_n.wgsl` when `sources.len() > 3` and all sources
    /// are axis-aligned rounded rectangles.
    #[default]
    Auto,
    /// Always use legacy 3-shape `weld.wgsl`; reject `> 3` sources.
    Legacy3,
    /// Always dispatch `weld_n.wgsl` for `1..=64` sources (forced via
    /// `MORF_WELD_BACKEND=weld_n`).
    WeldN,
}

impl WeldBackend {
    /// Resolve backend mode from `MORF_WELD_BACKEND` (`weld_n`, `legacy3`, or `auto`).
    pub fn from_env() -> Self {
        match std::env::var(WELD_BACKEND_ENV) {
            Ok(val) => Self::parse(&val),
            Err(_) => Self::Auto,
        }
    }

    /// Parse a backend selector string (case-insensitive).
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "weld_n" | "weldn" | "n" => Self::WeldN,
            "legacy3" | "legacy" | "weld3" => Self::Legacy3,
            _ => Self::Auto,
        }
    }

    /// Decide whether a weld with `source_count` shapes should dispatch on `WeldN`
    /// (`Ok(true)`) or legacy `weld.wgsl` (`Ok(false)`).
    pub fn use_weld_n(self, source_count: usize, all_axis_aligned: bool) -> Result<bool, Error> {
        if source_count == 0 {
            return Err(Error::Unsupported("weld requires at least one source"));
        }
        match self {
            Self::Legacy3 => {
                if source_count > ANALYTIC_SOURCES {
                    Err(Error::Unsupported(
                        "legacy weld backend supports at most 3 sources",
                    ))
                } else {
                    Ok(false)
                }
            }
            Self::WeldN => {
                if source_count > morf_weld::MAX_SOURCES {
                    Err(Error::Unsupported(
                        "weld_n backend supports at most 64 sources",
                    ))
                } else {
                    Ok(true)
                }
            }
            Self::Auto => {
                if source_count <= ANALYTIC_SOURCES {
                    Ok(false)
                } else if all_axis_aligned && source_count <= morf_weld::MAX_SOURCES {
                    Ok(true)
                } else {
                    Err(Error::Unsupported(
                        "weld_n auto dispatch requires 1..=64 axis-aligned rounded rectangles",
                    ))
                }
            }
        }
    }
}

struct WeldNPipeline {
    pipeline: morf_hal::RenderPipeline,
    layout: morf_hal::BindGroupLayout,
}

impl WeldNPipeline {
    fn new(device: &morf_hal::Device) -> Self {
        let layout = device.create_bind_group_layout(&morf_hal::BindGroupLayoutDescriptor {
            label: Some("MORF weld_n bindings"),
            entries: &[
                morf_hal::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: morf_hal::ShaderStages::VERTEX_FRAGMENT,
                    ty: morf_hal::BindingType::Buffer {
                        ty: morf_hal::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(WELD_N_UNIFORM_BYTES as u64),
                    },
                    count: None,
                },
                morf_hal::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: morf_hal::ShaderStages::FRAGMENT,
                    ty: morf_hal::BindingType::Texture {
                        sample_type: morf_hal::TextureSampleType::Float { filterable: false },
                        view_dimension: morf_hal::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&morf_hal::PipelineLayoutDescriptor {
            label: Some("MORF weld_n layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let module = device.create_shader_module(morf_hal::ShaderModuleDescriptor {
            label: Some("MORF weld_n"),
            source: morf_hal::ShaderSource::Morf(morf_hal::ShaderId::WeldN),
        });
        let pipeline = gate(device, || {
            device.create_render_pipeline(&morf_hal::RenderPipelineDescriptor {
                label: Some("MORF weld_n"),
                layout: Some(&pipeline_layout),
                vertex: morf_hal::VertexState {
                    module: &module,
                    entry_point: Some("vs_main"),
                    compilation_options: morf_hal::PipelineCompilationOptions,
                    buffers: &[],
                },
                primitive: morf_hal::PrimitiveState::default(),
                depth_stencil: None,
                multisample: morf_hal::MultisampleState,
                fragment: Some(morf_hal::FragmentState {
                    module: &module,
                    entry_point: Some("fs_hybrid"),
                    compilation_options: morf_hal::PipelineCompilationOptions,
                    targets: &[Some(morf_hal::ColorTargetState {
                        format: morf_hal::TextureFormat::Rgba8Unorm,
                        blend: None,
                        write_mask: morf_hal::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        });
        Self { pipeline, layout }
    }
}

/// Per-slot GPU buffers and `Rgba32Float` source texture, allocated lazily only
/// for slots that actually render via [`WeldNPass`].
pub(crate) struct WeldNResources {
    uniform: morf_hal::Buffer,
    source_texture: morf_hal::Texture,
    capacity_rows: u32,
    bind: morf_hal::BindGroup,
    uploaded_uniforms: Option<[u8; WELD_N_UNIFORM_BYTES]>,
    uploaded_texels: Option<Vec<u8>>,
    rendered_uniforms: Option<[u8; WELD_N_UNIFORM_BYTES]>,
    rendered_texels: Option<Vec<u8>>,
    pending_uniforms: Option<[u8; WELD_N_UNIFORM_BYTES]>,
    pending_texels: Option<Vec<u8>>,
}

impl WeldNResources {
    fn new(device: &morf_hal::Device, layout: &morf_hal::BindGroupLayout, rows: u32) -> Self {
        let capacity_rows = rows
            .max(4)
            .next_power_of_two()
            .min(morf_weld::MAX_SOURCES as u32);
        let uniform = device.create_buffer(&morf_hal::BufferDescriptor {
            label: Some("MORF weld_n uniforms"),
            size: WELD_N_UNIFORM_BYTES as u64,
            usage: morf_hal::BufferUsages::UNIFORM | morf_hal::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let (source_texture, bind) =
            Self::create_source_binding(device, layout, &uniform, capacity_rows);
        Self {
            uniform,
            source_texture,
            capacity_rows,
            bind,
            uploaded_uniforms: None,
            uploaded_texels: None,
            rendered_uniforms: None,
            rendered_texels: None,
            pending_uniforms: None,
            pending_texels: None,
        }
    }

    fn create_source_binding(
        device: &morf_hal::Device,
        layout: &morf_hal::BindGroupLayout,
        uniform: &morf_hal::Buffer,
        rows: u32,
    ) -> (morf_hal::Texture, morf_hal::BindGroup) {
        let source_texture = device.create_texture(&morf_hal::TextureDescriptor {
            label: Some("MORF weld_n sources"),
            size: morf_hal::Extent3d {
                width: WELD_N_TEXELS_PER_SOURCE,
                height: rows.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: morf_hal::TextureDimension::D2,
            format: morf_hal::TextureFormat::Rgba32Float,
            usage: morf_hal::TextureUsages::TEXTURE_BINDING | morf_hal::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let source_view = source_texture.create_view(&morf_hal::TextureViewDescriptor::default());
        let bind = device.create_bind_group(&morf_hal::BindGroupDescriptor {
            label: Some("MORF weld_n bind"),
            layout,
            entries: &[
                morf_hal::BindGroupEntry {
                    binding: 0,
                    resource: uniform.as_entire_binding(),
                },
                morf_hal::BindGroupEntry {
                    binding: 1,
                    resource: morf_hal::BindingResource::TextureView(&source_view),
                },
            ],
        });
        (source_texture, bind)
    }

    fn ensure_capacity(
        &mut self,
        device: &morf_hal::Device,
        layout: &morf_hal::BindGroupLayout,
        rows: u32,
    ) {
        if rows <= self.capacity_rows {
            return;
        }
        let next_rows = rows.next_power_of_two().min(morf_weld::MAX_SOURCES as u32);
        let (source_texture, bind) =
            Self::create_source_binding(device, layout, &self.uniform, next_rows);
        self.source_texture = source_texture;
        self.capacity_rows = next_rows;
        self.bind = bind;
        self.uploaded_texels = None;
        self.rendered_texels = None;
    }

    pub(crate) fn is_rendered(&self, packed: &PackedWeldN) -> bool {
        self.rendered_uniforms.as_ref() == Some(&packed.uniforms)
            && self
                .rendered_texels
                .as_ref()
                .is_some_and(|old| *old == packed.texel_bytes())
    }

    pub(crate) fn invalidate_rendered(&mut self) {
        self.rendered_uniforms = None;
        self.rendered_texels = None;
    }

    pub(crate) fn submitted(&mut self) {
        if let Some(u) = self.pending_uniforms.take() {
            self.rendered_uniforms = Some(u);
        }
        if let Some(t) = self.pending_texels.take() {
            self.rendered_texels = Some(t);
        }
    }

    pub(crate) fn aborted(&mut self) {
        self.pending_uniforms = None;
        self.pending_texels = None;
    }
}

/// Shared, lazily-initialized `WeldN` GPU render pass.
///
/// Cloning shares the same `Arc<Mutex<Option<Arc<WeldNPipeline>>>>` so multiple
/// windows on one device compile `weld_n.wgsl` at most once, and only on first use.
#[derive(Clone)]
pub struct WeldNPass {
    device: morf_hal::Device,
    pipeline: Arc<Mutex<Option<Arc<WeldNPipeline>>>>,
}

impl WeldNPass {
    /// Create a lazy handle without compiling any shader or GPU pipeline.
    pub fn new(device: &morf_hal::Device) -> Self {
        Self {
            device: device.clone(),
            pipeline: Arc::new(Mutex::new(None)),
        }
    }

    /// Returns `true` once the `WeldN` GPU pipeline has been compiled on first use.
    pub fn is_initialized(&self) -> bool {
        self.pipeline
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    fn get_or_init_pipeline(&self) -> Arc<WeldNPipeline> {
        let mut guard = self.pipeline.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = guard.as_ref() {
            return Arc::clone(existing);
        }
        let compiled = Arc::new(WeldNPipeline::new(&self.device));
        *guard = Some(Arc::clone(&compiled));
        compiled
    }

    /// Lazily compile the `WeldN` pipeline (if needed), upload changed uniforms
    /// and `Rgba32Float` source texels, and record the GPU render pass.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors WeldTextures::encode resource handles without wrapper churn"
    )]
    pub(crate) fn render(
        &self,
        queue: &morf_hal::Queue,
        resources: &mut Option<WeldNResources>,
        packed: &PackedWeldN,
        target: &morf_hal::TextureView,
        size: [u32; 2],
        encoder: &mut morf_hal::CommandEncoder,
        stats: &mut EffectStats,
    ) -> Result<(), Error> {
        if packed.source_count == 0 || packed.source_count as usize > morf_weld::MAX_SOURCES {
            return Err(Error::Unsupported("weld_n requires 1..=64 sources"));
        }
        let pipe = self.get_or_init_pipeline();
        let res = resources.get_or_insert_with(|| {
            WeldNResources::new(&self.device, &pipe.layout, packed.source_count)
        });
        res.ensure_capacity(&self.device, &pipe.layout, packed.source_count);

        if res.uploaded_uniforms.as_ref() != Some(&packed.uniforms) {
            queue.write_buffer(&res.uniform, 0, &packed.uniforms);
            stats.uniform_upload_bytes += WELD_N_UNIFORM_BYTES as u64;
            stats.uniform_writes += 1;
            res.uploaded_uniforms = Some(packed.uniforms);
        }

        let texel_bytes = packed.texel_bytes();
        if res.uploaded_texels.as_ref() != Some(&texel_bytes) {
            queue.write_texture(
                morf_hal::TexelCopyTextureInfo {
                    texture: &res.source_texture,
                    mip_level: 0,
                    origin: morf_hal::Origin3d { x: 0, y: 0, z: 0 },
                    aspect: morf_hal::TextureAspect::All,
                },
                &texel_bytes,
                morf_hal::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(WELD_N_SOURCE_BYTES as u32),
                    rows_per_image: Some(packed.source_count),
                },
                morf_hal::Extent3d {
                    width: WELD_N_TEXELS_PER_SOURCE,
                    height: packed.source_count,
                    depth_or_array_layers: 1,
                },
            );
            res.uploaded_texels = Some(texel_bytes.clone());
        }

        let needs_draw = res.rendered_uniforms.as_ref() != Some(&packed.uniforms)
            || res.rendered_texels.as_ref() != Some(&texel_bytes);
        if needs_draw {
            let attachment = Some(morf_hal::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: morf_hal::Operations {
                    load: morf_hal::LoadOp::Clear(morf_hal::Color::TRANSPARENT),
                    store: morf_hal::StoreOp::Store,
                },
            });
            let mut pass = encoder.begin_render_pass(&morf_hal::RenderPassDescriptor {
                label: Some("MORF weld_n material"),
                color_attachments: &[attachment],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipe.pipeline);
            pass.set_bind_group(0, &res.bind, &[]);
            pass.set_viewport(0.0, 0.0, size[0] as f32, size[1] as f32, 0.0, 1.0);
            pass.set_scissor_rect(0, 0, size[0], size[1]);
            pass.draw(0..6, 0..1);
            res.pending_uniforms = Some(packed.uniforms);
            res.pending_texels = Some(texel_bytes);
            stats.effect_draws += 1;
            stats.effect_pixels += u64::from(size[0]) * u64::from(size[1]);
        }
        Ok(())
    }
}
