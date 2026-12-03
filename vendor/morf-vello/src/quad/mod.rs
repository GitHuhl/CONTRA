//! The instanced SDF pass: every ordinary UI primitive as an instance of one
//! quad pipeline, antialiased in the fragment shader, in one draw call. No
//! compute shaders and no storage buffers, so it runs on a GLES 3 / WebGL2
//! class device.
//!
//! It draws rounded rects (filled or stroked, solid, gradient or image),
//! analytic drop and inset shadows, rect clips and glyph runs from a
//! coverage atlas, under any affine transform for shapes and translation
//! plus uniform scale for text; and any path, filled, stroked, blurred as a
//! drop shadow or clipping, from line segments in a data texture (see
//! [`path`]). Group layers (opacity, blend modes, masks), backdrop blurs,
//! weld materials and host textures go through offscreen targets only when
//! they must (see [`layer`]). Anything else in a paint list is reported by
//! [`classify`]; it is never skipped or approximated. An entry refused for
//! what it paints (a vector, a colour glyph) is rasterised alone on the CPU
//! and drawn as an image (see [`patch`]); a list the pass cannot draw around
//! is refused by [`QuadRenderer::render`].
//!
//! Bindings: group 0 is the view (a uniform slot at a dynamic offset: the
//! target's size and device origin), the glyph atlas (an `R8Unorm` array,
//! one layer a page), a linear clamping sampler and the path records (an
//! `Rgba32Float` texture read by `textureLoad`); group 1 is one texture and
//! the snapshot a blending layer composites onto. A texture instance needs
//! its texture bound, so a run of instances is drawn in one call until one
//! wants a different texture than the run already holds: a list with no
//! images, or one image, is one draw call.

mod build;
mod damage;
mod gpu;
mod layer;
mod list;
mod offscreen;
mod patch;
mod path;
mod ramp;
#[cfg(test)]
mod tests;
mod text;

use crate::effects::WeldTextures;
use crate::kurbo::Affine;
use build::{Instance, SLOTS, Walk};
use damage::Retained;
pub use damage::{RECTS, Rects};
use gpu::{atlas_texture, image_group, image_texture, instance_buffer, path_texture, view_group};
use layer::Kind;
use list::{Instances, Welds};
use morf_scene::{Layer, Painted, ResolvedScene};
use offscreen::{Draw, Offscreen, Slots};
use rustc_hash::FxHashMap;

pub use build::{MAX_GLYPH_PX, MAX_STOPS};
/// Vertex attributes (and inter-stage variables) one instance takes: what a
/// device must offer, at 16 bytes each of instance stride.
pub const INSTANCE_SLOTS: usize = SLOTS;
pub use layer::OFFSCREEN_BUDGET;
pub use offscreen::BLUR_SHADER;
pub use path::PATH_BUDGET;

/// The WGSL of the pass, for validation and tooling.
pub const SHADER: &str = morf_shaders::QUAD_WGSL;

/// Why the pass cannot draw an entry yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Reason {
    /// A glyph run with a bitmap or colour glyph in it (found when drawn,
    /// not by [`classify`]).
    Text,
    /// A glyph the atlas takes found it full: the frame empties the atlas
    /// and draws again, so a caller never sees this (found when drawn).
    GlyphBudget,
    /// An image paint on a glyph run.
    Image,
    /// An image larger than the device's largest texture (found when
    /// drawn).
    ImageSize,
    /// A retained vector paint.
    Vector,
    /// A path the geometry kernel refuses to convert (a malformed arc), as
    /// [`crate::paint`] refuses the whole list over it.
    Path,
    /// More path records in one frame than the path budget holds, even
    /// emptied (found when drawn).
    PathBudget,
    /// A third rounded, rotated or path clip in force: an instance carries
    /// one rounded rect and one path, and a second rounded rect rides as a
    /// path, so two nest but not three (and not a path inside a path).
    ClipDepth,
    /// A blend layer's end with none open, a layer never closed, or a mask
    /// outside any layer: a malformed list (found when drawn).
    Layer,
    /// External GPU material drawn without a weld pool (see
    /// [`QuadRenderer::render_scene`]), or naming a weld the scene does not
    /// hold (found when drawn).
    External,
    /// Offscreen surface identities exhausted, or more target bytes than the budget allows (see
    /// [`QuadRenderer::set_offscreen_budget`]; found when drawn).
    Offscreen,
    /// A non-finite transform.
    NonFinite,
}

impl Reason {
    pub const ALL: [Self; 12] = [
        Self::Text,
        Self::GlyphBudget,
        Self::Image,
        Self::ImageSize,
        Self::Vector,
        Self::Path,
        Self::PathBudget,
        Self::ClipDepth,
        Self::Layer,
        Self::External,
        Self::Offscreen,
        Self::NonFinite,
    ];
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

/// How much of a paint list the pass can draw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    /// Entries the pass draws, or accepts as drawing nothing (clip ends, a
    /// zero-area transform).
    pub supported: usize,
    /// Entries it cannot draw, per reason, indexed like [`Reason::ALL`].
    pub unsupported: [usize; Reason::ALL.len()],
}

impl Coverage {
    pub fn unsupported(&self, reason: Reason) -> usize {
        self.unsupported[reason as usize]
    }
    /// Every entry the pass can draw.
    pub fn complete(&self) -> bool {
        self.unsupported.iter().all(|&n| n == 0)
    }
}

/// How much of `paint` the pass can draw, under a caller transform that
/// keeps axes (a scale and a translation, as every host uses). A host that
/// rotates the whole scene turns square clips into general ones, which can
/// classify differently; [`QuadRenderer::render`] checks under the real one.
/// External material counts as drawable: [`QuadRenderer::render_scene`]
/// draws it.
pub fn classify(paint: &[Painted]) -> Coverage {
    let mut walk = Walk::default();
    walk.paths.begin();
    walk.begin();
    let mut scratch: Instance = [[0.; 4]; SLOTS];
    let mut coverage = Coverage::default();
    for p in paint {
        match walk.entry(p, Affine::IDENTITY, &mut scratch) {
            Ok(_) => coverage.supported += 1,
            Err(reason) => coverage.unsupported[reason as usize] += 1,
        }
    }
    coverage
}

/// Why [`QuadRenderer::render`] drew nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// Entry `index` of the list is something the pass cannot draw.
    Unsupported { index: usize, reason: Reason },
    /// The target size is zero or the transform is not finite.
    Target,
    /// The weld pool could not draw a material this frame.
    Weld(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported { index, reason } => {
                write!(
                    f,
                    "paint entry {index} is unsupported by the quad pass: {reason}"
                )
            }
            Self::Target => f.write_str("quad pass target is empty or its transform is not finite"),
            Self::Weld(e) => write!(f, "quad pass weld: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// What the last [`QuadRenderer::render`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    /// Whether `render` encoded a render pass at all.
    pub drawn: bool,
    /// The box (`x y w h`) around what a partial frame redrew; `None` for
    /// a frame drawn whole or not at all.
    pub damage: Option<[u32; 4]>,
    /// The rects a partial frame redrew, inside `damage`: far-apart changes
    /// each repaint their own.
    pub rects: Rects,
    /// Instances drawn.
    pub instances: usize,
    /// Draw calls, in every pass: one a pass, plus one each time an
    /// instance needs a different texture than its run holds.
    pub draws: usize,
    /// Render passes: the frame's, and each offscreen target's drawn this
    /// frame (a blurred backdrop takes three or four).
    pub passes: usize,
    /// Bytes the offscreen targets hold after the frame, kept and pooled.
    pub offscreen_bytes: u64,
    /// Glyph cells rasterised this frame.
    pub rasterised: u64,
    /// Bytes written to the atlas this frame, cells and clears.
    pub uploaded: usize,
    /// Bytes the glyph atlas texture holds.
    pub atlas_bytes: u64,
    /// Path records built this frame.
    pub paths_built: u64,
    /// Bytes written to the path texture this frame.
    pub path_uploaded: usize,
    /// Bytes the path texture holds.
    pub path_bytes: u64,
}

/// The default glyph atlas budget: four 1024-pixel pages.
pub const ATLAS_BUDGET: usize = 4 << 20;

const STRIDE: u64 = (SLOTS * 16) as u64;

/// The pass: one pipeline, one instance buffer that grows and is then
/// reused, a glyph atlas texture and one texture per image; offscreen
/// targets and their pipelines once a frame needs them.
pub struct QuadRenderer {
    pipeline: morf_hal::RenderPipeline,
    /// The same pass unblended: it draws [`build::clear`] under a scissor.
    clear: morf_hal::RenderPipeline,
    module: morf_hal::ShaderModule,
    layout: morf_hal::PipelineLayout,
    /// Every pass's uniform slot, at dynamic offsets: see [`Slots`].
    uniforms: morf_hal::Buffer,
    slots: Slots,
    view_layout: morf_hal::BindGroupLayout,
    image_layout: morf_hal::BindGroupLayout,
    sampler: morf_hal::Sampler,
    bind: morf_hal::BindGroup,
    /// A 1x1 texture: what an unbound texture slot holds.
    blank: morf_hal::TextureView,
    /// Group 1 for a run that samples no texture.
    no_image: morf_hal::BindGroup,
    atlas: morf_hal::Texture,
    paths: morf_hal::Texture,
    instances: morf_hal::Buffer,
    cpu: Instances,
    groups: Vec<morf_hal::BindGroup>,
    offscreen: Option<Offscreen>,
    /// Host textures by key (see [`QuadRenderer::set_texture`]).
    hosts: FxHashMap<u64, Host>,
    /// Host textures set or removed since the last frame.
    touched: Vec<u64>,
    /// Each drawn weld texture's group, by allocation id.
    welds: FxHashMap<u64, morf_hal::BindGroup>,
    /// Welds whose texture this frame drew anew, by key.
    redrawn: Vec<std::sync::Arc<str>>,
    frame: Frame,
    retained: Option<Retained>,
    /// Entries drawn from a CPU raster in place of what the pass refused.
    patches: patch::Patches,
    /// The entry boxes of the frame on screen, while a frame that may be
    /// refused rebuilds them.
    boxes: Vec<[f32; 4]>,
    /// Where every pipeline is built through, offscreen ones included.
    cache: Option<morf_hal::PipelineCache>,
    /// A profiling hook: when set, the frame's first render pass writes its
    /// start and its last its end to queries 0 and 1 of this set (the device
    /// needs `TIMESTAMP_QUERY`).
    pub timestamps: Option<morf_hal::QuerySet>,
}

struct Host {
    view: morf_hal::TextureView,
    group: Option<morf_hal::BindGroup>,
}

impl QuadRenderer {
    pub fn new(device: &morf_hal::Device, format: morf_hal::TextureFormat) -> Self {
        Self::with_budgets(device, format, ATLAS_BUDGET, PATH_BUDGET)
    }

    /// [`QuadRenderer::new`] whose pipelines, offscreen ones included, are
    /// built through `cache` (a device with `PIPELINE_CACHE`).
    pub fn with_cache(
        device: &morf_hal::Device,
        format: morf_hal::TextureFormat,
        cache: Option<&morf_hal::PipelineCache>,
    ) -> Self {
        Self::build(device, format, ATLAS_BUDGET, PATH_BUDGET, cache)
    }

    /// A pass whose glyph atlas holds at most `budget` bytes: square
    /// single-channel pages of up to 1024 pixels, as many as fit, at least
    /// one. Glyphs unused for 64 frames are evicted; a frame that needs more
    /// than fits empties the atlas and rasterises again, and a glyph that
    /// still has no room is drawn from its outline.
    pub fn with_atlas_budget(
        device: &morf_hal::Device,
        format: morf_hal::TextureFormat,
        budget: usize,
    ) -> Self {
        Self::with_budgets(device, format, budget, PATH_BUDGET)
    }

    /// A pass with a glyph atlas of `atlas` bytes (see
    /// [`QuadRenderer::with_atlas_budget`]) and a path texture of at most
    /// `paths` bytes. A path record no entry of the frame uses is reused
    /// when space runs short; a frame whose records do not fit empties the
    /// texture and builds them again.
    pub fn with_budgets(
        device: &morf_hal::Device,
        format: morf_hal::TextureFormat,
        budget: usize,
        paths: usize,
    ) -> Self {
        Self::build(device, format, budget, paths, None)
    }

    fn build(
        device: &morf_hal::Device,
        format: morf_hal::TextureFormat,
        budget: usize,
        paths: usize,
        cache: Option<&morf_hal::PipelineCache>,
    ) -> Self {
        let limits = device.limits();
        let mut side = 1024.min(limits.max_texture_dimension_2d);
        while side > 64 && (side * side) as usize > budget {
            side /= 2;
        }
        let pages =
            (budget / (side * side) as usize).clamp(1, limits.max_texture_array_layers as usize);
        let module = device.create_shader_module(morf_hal::ShaderModuleDescriptor {
            label: Some("morf quad"),
            source: morf_hal::ShaderSource::Morf(morf_hal::ShaderId::Quad),
        });
        let (view_layout, image_layout) = gpu::layouts(device);
        let layout = device.create_pipeline_layout(&morf_hal::PipelineLayoutDescriptor {
            label: Some("morf quad"),
            bind_group_layouts: &[Some(&view_layout), Some(&image_layout)],
            immediate_size: 0,
        });
        let clear = gpu::pipeline(device, &module, &layout, format, None, cache);
        let pipeline = gpu::pipeline(device, &module, &layout, format, Some(gpu::OVER), cache);
        let uniforms = gpu::uniforms(device, 4);
        let sampler = device.create_sampler(&morf_hal::SamplerDescriptor {
            label: Some("morf quad image"),
            mag_filter: morf_hal::FilterMode::Linear,
            min_filter: morf_hal::FilterMode::Linear,
            ..Default::default()
        });
        let atlas = atlas_texture(device, u32::from(side as u16), 1);
        let path_rows = path_texture(device, 1);
        let bind = view_group(
            device,
            &view_layout,
            &uniforms,
            &atlas,
            &path_rows,
            &sampler,
        );
        let blank =
            image_texture(device, 1, 1).create_view(&morf_hal::TextureViewDescriptor::default());
        let no_image = image_group(device, &image_layout, &blank, &blank);
        let mut cpu = Instances::new(side as u16, pages);
        cpu.walk.max_image = limits.max_texture_dimension_2d;
        cpu.walk.paths = path::Store::new(paths, limits.max_texture_dimension_2d);
        Self {
            pipeline,
            clear,
            module,
            layout,
            uniforms,
            slots: Slots::default(),
            view_layout,
            image_layout,
            sampler,
            bind,
            blank,
            no_image,
            atlas,
            paths: path_rows,
            instances: instance_buffer(device, 256),
            cpu,
            groups: Vec::new(),
            offscreen: None,
            hosts: FxHashMap::default(),
            touched: Vec::new(),
            welds: FxHashMap::default(),
            redrawn: Vec::new(),
            frame: Frame::default(),
            retained: None,
            patches: patch::Patches::default(),
            boxes: Vec::new(),
            cache: cache.cloned(),
            timestamps: None,
        }
    }

    /// What the last frame drew, rasterised and uploaded.
    pub fn frame(&self) -> Frame {
        self.frame
    }

    /// Forget what the last target holds: the next frame redraws whole.
    /// Call it when something other than this pass drew on the target.
    pub fn invalidate(&mut self) {
        self.retained = None;
    }

    /// Hold at most `bytes` of offscreen target a frame (default
    /// [`OFFSCREEN_BUDGET`]): a frame asking for more is refused at the
    /// entry that crossed it, [`Reason::Offscreen`].
    pub fn set_offscreen_budget(&mut self, bytes: u64) {
        self.cpu.layers.budget = bytes;
    }

    /// Paint `texture` wherever the scene carries [`morf_scene::Image::texture`]
    /// with this `key`, as [`crate::effects::GpuRenderer::set_texture`]
    /// does: `Rgba8Unorm`, straight alpha, `TEXTURE_BINDING`. It is sampled
    /// in place, never copied; call again after drawing into it, so the
    /// next frame redraws what samples it. An image whose key is not set
    /// paints its solid stand-in.
    pub fn set_texture(&mut self, key: u64, texture: &morf_hal::Texture) {
        let view = texture.create_view(&morf_hal::TextureViewDescriptor::default());
        self.hosts.insert(key, Host { view, group: None });
        self.cpu
            .walk
            .hosted
            .insert(key, [texture.width(), texture.height()]);
        self.touched.push(key);
    }

    pub fn remove_texture(&mut self, key: u64) {
        if self.hosts.remove(&key).is_some() {
            self.cpu.walk.hosted.remove(&key);
            self.touched.push(key);
        }
    }

    /// Draw `paint` on `target` (`size` pixels, cleared to transparent
    /// first) under `transform`, the transform [`crate::paint`] takes: the
    /// device scale, usually. Every entry is checked first, so a list with
    /// an unsupported entry draws nothing and names the first such entry.
    /// External material is [`Reason::External`] here: see
    /// [`QuadRenderer::render_scene`].
    ///
    /// The pass assumes `target` still holds what it drew last, when it is
    /// the same view (see [`QuadRenderer::invalidate`]). Then a frame whose
    /// list, transform and size are unchanged draws nothing, and one where
    /// entries changed in place redraws only the device rect they cover,
    /// old and new, under a scissor; any other frame redraws whole. A kept
    /// offscreen target (a group layer, a blurred backdrop) is drawn again
    /// only when something it shows changed.
    pub fn render(
        &mut self,
        device: &morf_hal::Device,
        queue: &morf_hal::Queue,
        paint: &[Painted],
        transform: Affine,
        target: &morf_hal::TextureView,
        size: [u32; 2],
    ) -> Result<(), Error> {
        self.draw(device, queue, paint, None, transform, target, size)
    }

    /// [`QuadRenderer::render`] of `scene`'s paint list, with its welds:
    /// each visible weld's material is drawn into its texture in `welds`
    /// (the weld pass `GpuRenderer` uses) when it changed, and sampled
    /// straight from there in its slot. A weld that changed redraws its
    /// slot, and whatever samples it: a backdrop over it, a layer it is in.
    /// Returns the weld pool's account of the frame.
    #[expect(
        clippy::too_many_arguments,
        reason = "render's arguments and the weld pool"
    )]
    pub fn render_scene(
        &mut self,
        device: &morf_hal::Device,
        queue: &morf_hal::Queue,
        scene: &ResolvedScene,
        welds: &mut WeldTextures,
        transform: Affine,
        target: &morf_hal::TextureView,
        size: [u32; 2],
    ) -> Result<crate::effects::EffectStats, Error> {
        if size.contains(&0) || !transform.as_coeffs().iter().all(|v| v.is_finite()) {
            return Err(Error::Target);
        }
        let wanted: Vec<_> = visible_welds(scene, transform, size).collect();
        let weld = |e: crate::effects::Error| Error::Weld(e.to_string());
        let mut stats = welds.begin(wanted.iter().copied()).map_err(weld)?;
        welds.forget_absent(|k| scene.external_weld(k).is_some());
        self.redrawn.clear();
        let mut encoder = None;
        for &(key, material) in &wanted {
            if welds.is_current(key, material) || self.redrawn.iter().any(|k| **k == *key) {
                continue;
            }
            let encoder = encoder.get_or_insert_with(|| {
                device.create_command_encoder(&morf_hal::CommandEncoderDescriptor {
                    label: Some("morf quad welds"),
                })
            });
            if let Err(e) = welds.encode(key, material, encoder, &mut stats) {
                welds.abort();
                return Err(weld(e));
            }
            self.redrawn.push(key.into());
        }
        if let Some(encoder) = encoder {
            queue.submit([encoder.finish()]);
        }
        welds.commit_submitted(&mut stats);
        let pool = &*welds;
        let welds = Some(Welds { scene, pool });
        let mut list = self.patches.begin(&scene.paint, transform, size);
        let done = loop {
            match self.draw(device, queue, &list, welds, transform, target, size) {
                Err(Error::Unsupported { index, reason })
                    if self
                        .patches
                        .patch(&mut list, index, reason, transform, size) => {}
                done => break done,
            }
        };
        self.patches.end();
        self.redrawn.clear();
        stats.cpu_patches = self.patches.count();
        done.map(|()| stats)
    }

    /// Build a list with no layers: only what changed since `old`, the
    /// list the target holds, when that is a small part of it.
    fn flat(
        &mut self,
        paint: &[Painted],
        old: Option<&[Painted]>,
        transform: Affine,
        size: [u32; 2],
        touched: &[u64],
    ) -> Result<Option<Rects>, Error> {
        let damage = match old {
            Some(old) => self.damage(old, paint, transform, size, touched)?,
            None => None,
        };
        match &damage {
            Some(rects) => {
                let boxes: Vec<[f32; 4]> = rects
                    .as_slice()
                    .iter()
                    .map(|&[x, y, w, h]| [x, y, x + w, y + h].map(|v| v as f32))
                    .collect();
                let keep = |_: usize, b: [f32; 4]| boxes.iter().any(|&r| build::overlaps(b, r));
                self.cpu.build(paint, transform, &keep, None)?;
            }
            None => {
                self.cpu.build(paint, transform, &|_, _| true, None)?;
            }
        }
        Ok(damage)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "render's arguments and the welds"
    )]
    fn draw(
        &mut self,
        device: &morf_hal::Device,
        queue: &morf_hal::Queue,
        paint: &[Painted],
        welds: Option<Welds>,
        transform: Affine,
        target: &morf_hal::TextureView,
        size: [u32; 2],
    ) -> Result<(), Error> {
        if size.contains(&0) || !transform.as_coeffs().iter().all(|v| v.is_finite()) {
            return Err(Error::Target);
        }
        let kept = self
            .retained
            .take()
            .filter(|r| r.transform == transform && r.size == size && r.target == *target);
        self.frame = Frame {
            atlas_bytes: self.frame.atlas_bytes,
            path_bytes: self.frame.path_bytes,
            offscreen_bytes: self.frame.offscreen_bytes,
            ..Frame::default()
        };
        let touched = std::mem::take(&mut self.touched);
        if kept.as_ref().is_some_and(|r| r.paint == paint)
            && touched.is_empty()
            && self.redrawn.is_empty()
        {
            self.retained = kept;
            return Ok(());
        }
        self.cpu.walk.size = size;
        self.boxes.clone_from(&self.cpu.boxes);
        self.cpu.begin(paint.len());
        let old = kept.as_ref().map(|r| &r.paint[..]);
        let layered = paint.iter().any(|p| {
            matches!(
                p.layer,
                Layer::Blend { .. }
                    | Layer::Unblend
                    | Layer::Mask
                    | Layer::AlphaMask
                    | Layer::Backdrop
                    | Layer::External
            )
        });
        let built = if layered {
            self.layered(paint, old, transform, size, welds, &touched)
                .map(|d| d.map(Rects::one))
        } else {
            self.flat(paint, old, transform, size, &touched)
        };
        let damage = match built {
            Ok(damage) => damage,
            Err(error) => {
                // A refused entry is patched and the list drawn again: a
                // flat one still repaints only what changed since the frame
                // on screen. A layered one, whose targets the walk has
                // begun, is drawn whole.
                if !layered {
                    self.retained = kept;
                    std::mem::swap(&mut self.cpu.boxes, &mut self.boxes);
                }
                self.touched = touched;
                return Err(error);
            }
        };
        let count = self.cpu.list.len();
        let mut retained = kept.map_or_default(|r| r.paint);
        retained.clear();
        retained.extend_from_slice(paint);
        self.retained = Some(Retained {
            paint: retained,
            transform,
            size,
            target: target.clone(),
        });
        self.upload_glyphs(device, queue);
        self.upload_paths(device, queue);
        let layers = &self.cpu.layers;
        if layers.offscreen() && self.offscreen.is_none() {
            let blank = self.blank.clone();
            let cache = self.cache.as_ref();
            self.offscreen = Some(crate::effects::gate(device, || {
                Offscreen::new(
                    device,
                    &self.module,
                    &self.layout,
                    &self.image_layout,
                    blank,
                    cache,
                )
            }));
        }
        if let Some(off) = &mut self.offscreen {
            off.prepare(device, &self.cpu.layers);
        }
        self.sweep_runs();
        let layers = &self.cpu.layers;
        let offscreen = layers
            .surfaces
            .iter()
            .skip(1)
            .any(|s| s.dirty && s.kind != Kind::Folded);
        let draw_main = damage.is_none_or(|d| d.as_slice().iter().any(|r| r[2] > 0 && r[3] > 0));
        if !draw_main && !offscreen {
            // Changed entries that cover no pixel.
            if let Some(off) = &mut self.offscreen {
                off.finish(&self.cpu.layers);
            }
            return Ok(());
        }
        self.cpu.list.push(build::clear(size));
        self.cpu.encode();
        if self.instances.size() < self.cpu.bytes.len() as u64 {
            let want = (count as u64 + 1).next_power_of_two();
            self.instances = instance_buffer(device, want);
        }
        queue.write_buffer(&self.instances, 0, &self.cpu.bytes);
        // Every pass's slot: the frame's, then at most four a target.
        let slots = 1 + 4 * self.cpu.layers.surfaces.len() as u64;
        if self.uniforms.size() < slots * offscreen::SLOT {
            self.uniforms = gpu::uniforms(device, slots.next_power_of_two());
            self.bind = view_group(
                device,
                &self.view_layout,
                &self.uniforms,
                &self.atlas,
                &self.paths,
                &self.sampler,
            );
        }
        self.slots.bytes.clear();
        let [w, h] = size.map(|v| v as f32);
        self.slots.push([w, h, 0., 0., 0., 0., 0., 0.]);
        let run_count = self.cpu.layers.runs.len();
        let batches =
            patch::pass_ranges(
                &self.cpu.layers.runs,
                0,
                patch::PASS_LIMIT,
                |bind| match bind {
                    layer::Bind::Image(image) if self.patches.is_patch(&image.rgba) => {
                        Some(image.rgba.as_ptr() as usize)
                    }
                    _ => None,
                },
            );
        let multi_pass = batches.len() > 1;
        let draws = if multi_pass {
            let mut stamp_pending = self.timestamps.is_some();
            let (passes, mut draws) = if offscreen {
                self.bind_runs_range(device, queue, 0..run_count, false);
                let mut encoder =
                    device.create_command_encoder(&morf_hal::CommandEncoderDescriptor {
                        label: Some("morf quad"),
                    });
                let draw = Draw {
                    runs: &self.cpu.layers.runs,
                    groups: &self.groups,
                    count: count as u32,
                    instances: self.instances.slice(..self.cpu.bytes.len() as u64),
                    view: &self.bind,
                    uniforms: &self.uniforms,
                    stamp: std::cell::Cell::new(self.timestamps.as_ref()),
                };
                let encoded = match &mut self.offscreen {
                    Some(off) => off.encode(
                        device,
                        &mut encoder,
                        &self.cpu.layers,
                        &draw,
                        &mut self.slots,
                    ),
                    None => (0, 0),
                };
                stamp_pending = draw.stamp.take().is_some();
                queue.write_buffer(&self.uniforms, 0, &self.slots.bytes);
                queue.submit([encoder.finish()]);
                self.groups.clear();
                encoded
            } else {
                queue.write_buffer(&self.uniforms, 0, &self.slots.bytes);
                (0, 0)
            };
            if draw_main {
                let total = batches.len();
                for (pass_idx, range) in batches.into_iter().enumerate() {
                    self.bind_runs_range(device, queue, range.clone(), false);
                    let mut encoder =
                        device.create_command_encoder(&morf_hal::CommandEncoderDescriptor {
                            label: Some("morf quad"),
                        });
                    let is_first = pass_idx == 0 && stamp_pending;
                    if is_first {
                        stamp_pending = false;
                    }
                    let is_last = pass_idx + 1 == total;
                    let draw = Draw {
                        runs: &self.cpu.layers.runs,
                        groups: &self.groups,
                        count: count as u32,
                        instances: self.instances.slice(..self.cpu.bytes.len() as u64),
                        view: &self.bind,
                        uniforms: &self.uniforms,
                        stamp: std::cell::Cell::new(None),
                    };
                    let load = if pass_idx == 0 && damage.is_none() {
                        morf_hal::LoadOp::Clear(morf_hal::Color::TRANSPARENT)
                    } else {
                        morf_hal::LoadOp::Load
                    };
                    let mut pass = encoder.begin_render_pass(&morf_hal::RenderPassDescriptor {
                        label: Some("morf quad"),
                        color_attachments: &[Some(morf_hal::RenderPassColorAttachment {
                            view: target,
                            depth_slice: None,
                            resolve_target: None,
                            ops: morf_hal::Operations {
                                load,
                                store: morf_hal::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: (is_first || is_last)
                            .then_some(self.timestamps.as_ref())
                            .flatten()
                            .map(|query_set| morf_hal::RenderPassTimestampWrites {
                                query_set,
                                beginning_of_pass_write_index: is_first.then_some(0),
                                end_of_pass_write_index: is_last.then_some(1),
                            }),
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    pass.set_bind_group(0, &self.bind, &[0]);
                    pass.set_bind_group(1, &self.no_image, &[]);
                    pass.set_vertex_buffer(0, draw.instances);
                    match &damage {
                        Some(rects) => {
                            for &[x, y, w, h] in rects.as_slice() {
                                pass.set_scissor_rect(x, y, w, h);
                                if pass_idx == 0 {
                                    pass.set_pipeline(&self.clear);
                                    pass.draw(0..4, count as u32..count as u32 + 1);
                                }
                                draws += draw.surface_runs(
                                    &mut pass,
                                    &self.pipeline,
                                    range.clone(),
                                    &self.groups,
                                );
                            }
                        }
                        None => {
                            draws += draw.surface_runs(
                                &mut pass,
                                &self.pipeline,
                                range.clone(),
                                &self.groups,
                            );
                        }
                    }
                    drop(pass);
                    queue.submit([encoder.finish()]);
                    self.groups.clear();
                }
                self.frame.passes = passes + total;
            } else {
                self.frame.passes = passes;
            }
            draws
        } else {
            self.bind_runs_range(device, queue, 0..run_count, true);
            let mut encoder = device.create_command_encoder(&morf_hal::CommandEncoderDescriptor {
                label: Some("morf quad"),
            });
            let draw = Draw {
                runs: &self.cpu.layers.runs,
                groups: &self.groups,
                count: count as u32,
                instances: self.instances.slice(..self.cpu.bytes.len() as u64),
                view: &self.bind,
                uniforms: &self.uniforms,
                stamp: std::cell::Cell::new(self.timestamps.as_ref()),
            };
            let (passes, mut draws) = match &mut self.offscreen {
                Some(off) => off.encode(
                    device,
                    &mut encoder,
                    &self.cpu.layers,
                    &draw,
                    &mut self.slots,
                ),
                None => (0, 0),
            };
            if draw_main {
                let first = draw.stamp.take().is_some();
                let mut pass = encoder.begin_render_pass(&morf_hal::RenderPassDescriptor {
                    label: Some("morf quad"),
                    color_attachments: &[Some(morf_hal::RenderPassColorAttachment {
                        view: target,
                        depth_slice: None,
                        resolve_target: None,
                        ops: morf_hal::Operations {
                            load: match damage {
                                Some(_) => morf_hal::LoadOp::Load,
                                None => morf_hal::LoadOp::Clear(morf_hal::Color::TRANSPARENT),
                            },
                            store: morf_hal::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: self.timestamps.as_ref().map(|query_set| {
                        morf_hal::RenderPassTimestampWrites {
                            query_set,
                            beginning_of_pass_write_index: first.then_some(0),
                            end_of_pass_write_index: Some(1),
                        }
                    }),
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_bind_group(0, &self.bind, &[0]);
                pass.set_bind_group(1, &self.no_image, &[]);
                pass.set_vertex_buffer(0, draw.instances);
                match &damage {
                    Some(rects) => {
                        for &[x, y, w, h] in rects.as_slice() {
                            pass.set_scissor_rect(x, y, w, h);
                            pass.set_pipeline(&self.clear);
                            pass.draw(0..4, count as u32..count as u32 + 1);
                            draws += draw.surface_runs(
                                &mut pass,
                                &self.pipeline,
                                0..run_count,
                                &self.groups,
                            );
                        }
                    }
                    None => {
                        draws += draw.surface_runs(
                            &mut pass,
                            &self.pipeline,
                            0..run_count,
                            &self.groups,
                        );
                    }
                }
                self.frame.passes = passes + 1;
            } else {
                self.frame.passes = passes;
            }
            queue.write_buffer(&self.uniforms, 0, &self.slots.bytes);
            queue.submit([encoder.finish()]);
            draws
        };
        if let Some(off) = &mut self.offscreen {
            off.finish(&self.cpu.layers);
            self.frame.offscreen_bytes = off.bytes();
        }
        self.frame.drawn = true;
        self.frame.damage = damage.map(|d| d.bounds());
        self.frame.rects = damage.unwrap_or_default();
        self.frame.instances = count;
        self.frame.draws = draws;
        Ok(())
    }
}

/// The welds of `scene` that land on a `size` target under `transform`:
/// the only ones [`QuadRenderer::render_scene`] draws.
pub(crate) fn visible_welds(
    scene: &ResolvedScene,
    transform: Affine,
    size: [u32; 2],
) -> impl Iterator<Item = (&str, &morf_weld::analytic::AnalyticWeld)> {
    let screen = crate::kurbo::Rect::new(0., 0., f64::from(size[0]), f64::from(size[1]));
    scene
        .paint
        .iter()
        .filter(|p| p.layer == Layer::External)
        .filter_map(move |p| {
            let e = scene.external_weld(&p.key)?;
            let b = e.bounds();
            let local = crate::kurbo::Rect::new(b.x0, b.y0, b.x1, b.y1);
            let on = crate::placed(transform, p)
                .transform_rect_bbox(local)
                .overlaps(screen);
            on.then_some((p.key.as_ref(), &*e.material))
        })
}
