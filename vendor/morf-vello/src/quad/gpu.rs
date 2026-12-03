//! The pass's textures, bind groups and instance buffer, and what brings
//! them up to date each frame.

use super::path::WIDTH;
use super::{QuadRenderer, STRIDE};
use std::num::NonZeroU64;

/// Premultiplied source-over, on encoded values, as `vello_cpu` blends.
pub const OVER: morf_hal::BlendState = morf_hal::BlendState {
    color: morf_hal::BlendComponent {
        src_factor: morf_hal::BlendFactor::One,
        dst_factor: morf_hal::BlendFactor::OneMinusSrcAlpha,
        operation: morf_hal::BlendOperation::Add,
    },
    alpha: morf_hal::BlendComponent {
        src_factor: morf_hal::BlendFactor::One,
        dst_factor: morf_hal::BlendFactor::OneMinusSrcAlpha,
        operation: morf_hal::BlendOperation::Add,
    },
};

const ATTRIBUTES: [morf_hal::VertexAttribute; super::build::SLOTS] = morf_hal::vertex_attr_array![
    0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4,
    4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Float32x4,
    8 => Float32x4, 9 => Float32x4, 10 => Float32x4, 11 => Float32x4,
    12 => Float32x4, 13 => Float32x4, 14 => Float32x4,
];

/// A uniform bound at a dynamic offset, [`super::offscreen::SLOT_BYTES`] of it.
pub fn uniform_entry(
    binding: u32,
    visibility: morf_hal::ShaderStages,
) -> morf_hal::BindGroupLayoutEntry {
    morf_hal::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: morf_hal::BindingType::Buffer {
            ty: morf_hal::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: NonZeroU64::new(super::offscreen::SLOT_BYTES),
        },
        count: None,
    }
}

/// One slot of `uniforms`, its offset given when the group is set.
pub fn slot(uniforms: &morf_hal::Buffer) -> morf_hal::BindingResource<'_> {
    morf_hal::BindingResource::Buffer(morf_hal::BufferBinding {
        buffer: uniforms,
        offset: 0,
        size: NonZeroU64::new(super::offscreen::SLOT_BYTES),
    })
}

pub fn uniforms(device: &morf_hal::Device, slots: u64) -> morf_hal::Buffer {
    device.create_buffer(&morf_hal::BufferDescriptor {
        label: Some("morf quad uniforms"),
        size: slots.max(1) * super::offscreen::SLOT,
        usage: morf_hal::BufferUsages::UNIFORM | morf_hal::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// The bind group layouts of the pass: the view's (group 0) and a run's
/// texture and the snapshot it may blend onto (group 1).
pub fn layouts(
    device: &morf_hal::Device,
) -> (morf_hal::BindGroupLayout, morf_hal::BindGroupLayout) {
    let texture = |binding, view_dimension, filterable| morf_hal::BindGroupLayoutEntry {
        binding,
        visibility: morf_hal::ShaderStages::FRAGMENT,
        ty: morf_hal::BindingType::Texture {
            sample_type: morf_hal::TextureSampleType::Float { filterable },
            view_dimension,
            multisampled: false,
        },
        count: None,
    };
    let view = device.create_bind_group_layout(&morf_hal::BindGroupLayoutDescriptor {
        label: Some("morf quad view"),
        entries: &[
            uniform_entry(0, morf_hal::ShaderStages::VERTEX_FRAGMENT),
            texture(1, morf_hal::TextureViewDimension::D2Array, true),
            morf_hal::BindGroupLayoutEntry {
                binding: 2,
                visibility: morf_hal::ShaderStages::FRAGMENT,
                ty: morf_hal::BindingType::Sampler(morf_hal::SamplerBindingType::Filtering),
                count: None,
            },
            texture(3, morf_hal::TextureViewDimension::D2, false),
        ],
    });
    let image = device.create_bind_group_layout(&morf_hal::BindGroupLayoutDescriptor {
        label: Some("morf quad image"),
        entries: &[
            texture(0, morf_hal::TextureViewDimension::D2, true),
            texture(1, morf_hal::TextureViewDimension::D2, false),
        ],
    });
    (view, image)
}

/// The quad pipeline into `format`, blending with `blend` (`None`: the
/// unblended clear).
pub fn pipeline(
    device: &morf_hal::Device,
    module: &morf_hal::ShaderModule,
    layout: &morf_hal::PipelineLayout,
    format: morf_hal::TextureFormat,
    blend: Option<morf_hal::BlendState>,
    cache: Option<&morf_hal::PipelineCache>,
) -> morf_hal::RenderPipeline {
    device.create_render_pipeline(&morf_hal::RenderPipelineDescriptor {
        label: Some("morf quad"),
        layout: Some(layout),
        vertex: morf_hal::VertexState {
            module,
            entry_point: Some("vs"),
            compilation_options: morf_hal::PipelineCompilationOptions,
            buffers: &[Some(morf_hal::VertexBufferLayout {
                array_stride: STRIDE,
                step_mode: morf_hal::VertexStepMode::Instance,
                attributes: &ATTRIBUTES,
            })],
        },
        primitive: morf_hal::PrimitiveState {
            topology: morf_hal::PrimitiveTopology::TriangleStrip,
        },
        depth_stencil: None,
        multisample: morf_hal::MultisampleState,
        fragment: Some(morf_hal::FragmentState {
            module,
            entry_point: Some("fs"),
            compilation_options: morf_hal::PipelineCompilationOptions,
            targets: &[Some(morf_hal::ColorTargetState {
                format,
                blend,
                write_mask: morf_hal::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache,
    })
}

/// Array layers for `pages` atlas pages. At least two: a one-layer array
/// can be taken for a plain 2D texture on GL.
pub fn atlas_layers(pages: usize) -> u32 {
    pages.max(2) as u32
}

pub fn atlas_texture(device: &morf_hal::Device, side: u32, layers: u32) -> morf_hal::Texture {
    device.create_texture(&morf_hal::TextureDescriptor {
        label: Some("morf quad glyphs"),
        size: morf_hal::Extent3d {
            width: side,
            height: side,
            depth_or_array_layers: atlas_layers(layers as usize),
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: morf_hal::TextureDimension::D2,
        format: morf_hal::TextureFormat::R8Unorm,
        usage: morf_hal::TextureUsages::TEXTURE_BINDING
            | morf_hal::TextureUsages::COPY_DST
            | morf_hal::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

pub fn image_texture(device: &morf_hal::Device, width: u32, height: u32) -> morf_hal::Texture {
    device.create_texture(&morf_hal::TextureDescriptor {
        label: Some("morf quad image"),
        size: morf_hal::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: morf_hal::TextureDimension::D2,
        format: morf_hal::TextureFormat::Rgba8Unorm,
        usage: morf_hal::TextureUsages::TEXTURE_BINDING | morf_hal::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

/// The path records: `rows` rows of [`WIDTH`] texels.
pub fn path_texture(device: &morf_hal::Device, rows: u32) -> morf_hal::Texture {
    device.create_texture(&morf_hal::TextureDescriptor {
        label: Some("morf quad paths"),
        size: morf_hal::Extent3d {
            width: WIDTH,
            height: rows.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: morf_hal::TextureDimension::D2,
        format: morf_hal::TextureFormat::Rgba32Float,
        usage: morf_hal::TextureUsages::TEXTURE_BINDING | morf_hal::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

pub fn view_group(
    device: &morf_hal::Device,
    layout: &morf_hal::BindGroupLayout,
    uniforms: &morf_hal::Buffer,
    atlas: &morf_hal::Texture,
    paths: &morf_hal::Texture,
    sampler: &morf_hal::Sampler,
) -> morf_hal::BindGroup {
    let view = atlas.create_view(&morf_hal::TextureViewDescriptor {
        dimension: Some(morf_hal::TextureViewDimension::D2Array),
        ..Default::default()
    });
    device.create_bind_group(&morf_hal::BindGroupDescriptor {
        label: Some("morf quad view"),
        layout,
        entries: &[
            morf_hal::BindGroupEntry {
                binding: 0,
                resource: slot(uniforms),
            },
            morf_hal::BindGroupEntry {
                binding: 1,
                resource: morf_hal::BindingResource::TextureView(&view),
            },
            morf_hal::BindGroupEntry {
                binding: 2,
                resource: morf_hal::BindingResource::Sampler(sampler),
            },
            morf_hal::BindGroupEntry {
                binding: 3,
                resource: morf_hal::BindingResource::TextureView(
                    &paths.create_view(&morf_hal::TextureViewDescriptor::default()),
                ),
            },
        ],
    })
}

/// Group 1: `view` sampled, over `under`.
pub fn image_group(
    device: &morf_hal::Device,
    layout: &morf_hal::BindGroupLayout,
    view: &morf_hal::TextureView,
    under: &morf_hal::TextureView,
) -> morf_hal::BindGroup {
    device.create_bind_group(&morf_hal::BindGroupDescriptor {
        label: Some("morf quad image"),
        layout,
        entries: &[
            morf_hal::BindGroupEntry {
                binding: 0,
                resource: morf_hal::BindingResource::TextureView(view),
            },
            morf_hal::BindGroupEntry {
                binding: 1,
                resource: morf_hal::BindingResource::TextureView(under),
            },
        ],
    })
}

pub fn instance_buffer(device: &morf_hal::Device, count: u64) -> morf_hal::Buffer {
    device.create_buffer(&morf_hal::BufferDescriptor {
        label: Some("morf quad instances"),
        size: count.max(1) * STRIDE,
        usage: morf_hal::BufferUsages::VERTEX | morf_hal::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

impl QuadRenderer {
    /// Bring the atlas texture up to date with what the frame rasterised:
    /// grown by a page, zeroed after a flush, and each new or evicted cell
    /// written.
    pub(super) fn upload_glyphs(&mut self, device: &morf_hal::Device, queue: &morf_hal::Queue) {
        let atlas = &mut self.cpu.atlas;
        let before = atlas.rasterised;
        atlas.rasterise();
        let side = u32::from(atlas.side());
        let layers = atlas_layers(atlas.pages());
        let grow = layers > self.atlas.depth_or_array_layers();
        if atlas.flushed || grow {
            let next = atlas_texture(device, side, layers);
            if !atlas.flushed {
                // The old pages, copied before this frame's cells land.
                let mut encoder =
                    device.create_command_encoder(&morf_hal::CommandEncoderDescriptor::default());
                encoder.copy_texture_to_texture(
                    self.atlas.as_image_copy(),
                    next.as_image_copy(),
                    self.atlas.size(),
                );
                queue.submit([encoder.finish()]);
            }
            self.atlas = next;
            self.bind = view_group(
                device,
                &self.view_layout,
                &self.uniforms,
                &self.atlas,
                &self.paths,
                &self.sampler,
            );
        }
        let mut uploaded = 0;
        for u in &atlas.uploads {
            let [x, y, w, h] = u.rect;
            let len = (w * h) as usize;
            queue.write_texture(
                morf_hal::TexelCopyTextureInfo {
                    texture: &self.atlas,
                    mip_level: 0,
                    origin: morf_hal::Origin3d { x, y, z: u.page },
                    aspect: morf_hal::TextureAspect::All,
                },
                &atlas.bytes[u.at..u.at + len],
                morf_hal::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w),
                    rows_per_image: Some(h),
                },
                morf_hal::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
            );
            uploaded += len;
        }
        self.frame.rasterised = atlas.rasterised - before;
        self.frame.uploaded = uploaded;
        self.frame.atlas_bytes = u64::from(side * side * self.atlas.depth_or_array_layers());
    }

    /// Sweep dropped image textures and welds no run of this frame samples.
    pub(super) fn sweep_runs(&mut self) {
        use super::layer::Bind;
        self.cpu.cache.sweep();
        let runs = &self.cpu.layers.runs;
        self.welds.retain(|id, _| {
            runs.iter()
                .any(|run| matches!(run.bind, Bind::Weld(run_id, _) if run_id == *id))
        });
    }

    /// Bind group 1 for `self.cpu.layers.runs[range]`: an image's, made once
    /// per image buffer and dropped with it (unless `cache_patches` is false
    /// for a multi-pass patch flush, where transient patch textures are
    /// released after each pass); a host texture's or a weld's, made once
    /// per texture; an offscreen target's.
    pub(super) fn bind_runs_range(
        &mut self,
        device: &morf_hal::Device,
        queue: &morf_hal::Queue,
        range: std::ops::Range<usize>,
        cache_patches: bool,
    ) {
        use super::layer::Bind;
        self.groups.clear();
        let cache = &mut self.cpu.cache;
        let patches = &self.patches;
        let blank = &self.blank;
        let layout = &self.image_layout;
        let offscreen = self.offscreen.as_ref();
        for run in &self.cpu.layers.runs[range] {
            let group = match &run.bind {
                Bind::None => self.no_image.clone(),
                Bind::Image(image) => {
                    if let Some(crate::Stored::Texture(group)) = cache.find(&image.rgba) {
                        self.groups.push(group.clone());
                        continue;
                    }
                    // The walk only hands over images `premultiply` takes.
                    let Some(pixels) = crate::premultiply(image) else {
                        unreachable!("the walk refuses an image it cannot hold");
                    };
                    let texture = image_texture(device, image.width, image.height);
                    queue.write_texture(
                        texture.as_image_copy(),
                        pixels.data_as_u8_slice(),
                        morf_hal::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(4 * image.width),
                            rows_per_image: Some(image.height),
                        },
                        texture.size(),
                    );
                    let view = texture.create_view(&morf_hal::TextureViewDescriptor::default());
                    let group = image_group(device, layout, &view, blank);
                    if cache_patches || !patches.is_patch(&image.rgba) {
                        cache.remember(&image.rgba, crate::Stored::Texture(group.clone()));
                    }
                    group
                }
                Bind::Host(key) => {
                    let host = self
                        .hosts
                        .get_mut(key)
                        .expect("the walk names a registered key");
                    host.group
                        .get_or_insert_with(|| image_group(device, layout, &host.view, blank))
                        .clone()
                }
                Bind::Weld(id, texture) => self
                    .welds
                    .entry(*id)
                    .or_insert_with(|| {
                        let view = texture.create_view(&morf_hal::TextureViewDescriptor::default());
                        image_group(device, layout, &view, blank)
                    })
                    .clone(),
                Bind::Surface(id) => offscreen.expect("targets").group(device, *id, None),
                Bind::Blend(id, under) => {
                    offscreen.expect("targets").group(device, *id, Some(*under))
                }
            };
            self.groups.push(group);
        }
    }

    /// Bring the path texture up to date with the records the frame built:
    /// grown, and every new record written.
    pub(super) fn upload_paths(&mut self, device: &morf_hal::Device, queue: &morf_hal::Queue) {
        let store = &mut self.cpu.walk.paths;
        let mut uploaded = 0;
        if store.rows() > self.paths.height() {
            // Every record again, into a texture with room for them all.
            self.paths = path_texture(device, store.rows());
            store.dirty.clear();
            store.dirty.push((0, store.texels.len() as u32));
            self.bind = view_group(
                device,
                &self.view_layout,
                &self.uniforms,
                &self.atlas,
                &self.paths,
                &self.sampler,
            );
        }
        let store = &mut self.cpu.walk.paths;
        for (at, len) in store.dirty.drain(..) {
            // A range, cut at row ends.
            let (mut at, end) = (at, at + len);
            while at < end {
                let x = at % WIDTH;
                let n = (WIDTH - x).min(end - at);
                let rows = if x == 0 { (end - at) / WIDTH } else { 0 };
                let (w, h) = if rows > 1 { (WIDTH, rows) } else { (n, 1) };
                let texels = &store.texels[at as usize..(at + w * h) as usize];
                queue.write_texture(
                    morf_hal::TexelCopyTextureInfo {
                        texture: &self.paths,
                        mip_level: 0,
                        origin: morf_hal::Origin3d {
                            x,
                            y: at / WIDTH,
                            z: 0,
                        },
                        aspect: morf_hal::TextureAspect::All,
                    },
                    &texels
                        .as_flattened()
                        .iter()
                        .flat_map(|v| v.to_ne_bytes())
                        .collect::<Vec<u8>>(),
                    morf_hal::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(16 * w),
                        rows_per_image: Some(h),
                    },
                    morf_hal::Extent3d {
                        width: w,
                        height: h,
                        depth_or_array_layers: 1,
                    },
                );
                uploaded += 16 * (w * h) as usize;
                at += w * h;
            }
        }
        self.frame.paths_built = store.built;
        self.frame.path_uploaded = uploaded;
        self.frame.path_bytes = 16 * u64::from(WIDTH * self.paths.height());
    }
}
