//! The one GPU host for a window MORF paints into: the surface, a device
//! chosen for it, and the retained [`GpuRenderer`]. Both standalone apps
//! (`morf-preview`) and embedded plugin editors drive this through
//! `morf-baseview`; only the window and how a surface is made from it stay theirs.
//!
//! Loss is handled here, not by a panic: a lost device (driver reset,
//! eGPU unplugged) is rebuilt on the next [`Host::present`], and a lost
//! surface is reported as [`Frame::SurfaceLost`] so the caller can hand a
//! fresh one to [`Host::replace_surface`].
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use morf_scene::ResolvedScene;

use crate::Canvas;
use crate::effects::{Budget, EffectStats, GpuRenderer};
use crate::kurbo::Affine;

mod initialization;
mod selection;
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub use initialization::InitGate;
pub use initialization::{BitmapPatch, GpuInit, Offscreen};
use selection::{adapter_rank, requested_limits, validate_renderer_requirements};
pub(crate) mod pipeline_cache;

/// A failed device rebuild waits this long before the next attempt, so a
/// GPU that keeps failing does not cost a device creation every frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureClass {
    Permanent,
    Transient,
}

/// Shared recovery policy: 250 ms doubling to 8 s. Permanent failures require reset.
#[derive(Debug, Default)]
pub struct Retry {
    failures: u32,
    deadline: Option<Instant>,
    disabled: bool,
}
impl Retry {
    pub fn ready(&self, now: Instant) -> bool {
        !self.disabled && self.deadline.is_none_or(|at| now >= at)
    }
    pub fn deadline(&self) -> Option<Instant> {
        (!self.disabled).then_some(self.deadline).flatten()
    }
    pub fn fail(&mut self, now: Instant, class: FailureClass) {
        self.disabled |= class == FailureClass::Permanent;
        let delay = Duration::from_millis(250 * (1u64 << self.failures.min(5)));
        self.failures = self.failures.saturating_add(1);
        self.deadline = Some(now + delay);
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Native instance policy: native backends first (`MORF_HAL_BACKEND=wgpu`
/// skips them), opt-in validation; through wgpu, static DXC where wgpu
/// links it (x86-64 MSVC) and HWND presentation without an acquisition wait.
pub fn instance_descriptor() -> morf_hal::InstanceDescriptor {
    let mut descriptor = morf_hal::InstanceDescriptor::new_without_display_handle_from_env();
    if std::env::var("MORF_GPU_DEBUG").is_ok_and(|v| v == "1") {
        descriptor.flags = morf_hal::InstanceFlags::DEBUG | morf_hal::InstanceFlags::VALIDATION;
    }
    #[cfg(any(feature = "wgpu", not(target_os = "linux")))]
    {
        use morf_hal::wgpu;
        descriptor.backend_options.dx12.shader_compiler = dx12_compiler();
        // Opaque windows use a standard HWND flip swapchain (`DxgiFromHwnd`);
        // `host::initialization::session_descriptor` upgrades `Translucent`
        // sessions to `DxgiFromVisual` (DirectComposition).
        descriptor.backend_options.dx12.presentation_system = wgpu::Dx12SwapchainKind::DxgiFromHwnd;
        descriptor.backend_options.dx12.latency_waitable_object =
            wgpu::Dx12UseFrameLatencyWaitableObject::DontWait;
    }
    crate::diagnostics::breadcrumb(
        "morf-vello",
        "backend_policy",
        &format!(
            "enabled={:?}; native={}; flags={:?}; windows_dx12_first={}",
            descriptor.backends,
            descriptor.native,
            descriptor.flags,
            cfg!(windows),
        ),
    );
    descriptor
}

#[cfg(any(feature = "wgpu", not(target_os = "linux")))]
fn dx12_compiler() -> morf_hal::wgpu::Dx12Compiler {
    use morf_hal::wgpu;
    if let Some(compiler) = wgpu::Dx12Compiler::from_env() {
        return compiler;
    }
    if cfg!(all(target_env = "msvc", not(target_arch = "aarch64"))) {
        return wgpu::Dx12Compiler::StaticDxc;
    }
    #[cfg(windows)]
    if let Some(path) = dynamic_dxc_path() {
        return wgpu::Dx12Compiler::DynamicDxc { dxc_path: path };
    }
    if cfg!(windows) {
        wgpu::Dx12Compiler::Fxc
    } else {
        wgpu::Dx12Compiler::Auto
    }
}

/// `descriptor` recompiled with FXC (SM 5.0 DXBC) for a DX12-only attempt
/// that failed with an implicitly chosen DXC: some legacy Windows 10 drivers
/// reject SM 6 DXIL. An explicit `WGPU_DX12_COMPILER` is never overridden.
fn dx12_fxc_retry(
    descriptor: &morf_hal::InstanceDescriptor,
) -> Option<morf_hal::InstanceDescriptor> {
    #[cfg(any(feature = "wgpu", not(target_os = "linux")))]
    {
        dx12_fxc_retry_for(
            descriptor,
            morf_hal::wgpu::Dx12Compiler::from_env().is_some(),
        )
    }
    #[cfg(not(any(feature = "wgpu", not(target_os = "linux"))))]
    {
        let _ = descriptor;
        None
    }
}

#[cfg(any(feature = "wgpu", not(target_os = "linux")))]
fn dx12_fxc_retry_for(
    descriptor: &morf_hal::InstanceDescriptor,
    explicit: bool,
) -> Option<morf_hal::InstanceDescriptor> {
    use morf_hal::wgpu::Dx12Compiler as C;
    let dxc = matches!(
        descriptor.backend_options.dx12.shader_compiler,
        C::StaticDxc | C::DynamicDxc { .. }
    );
    (!explicit && dxc && descriptor.backends == morf_hal::Backends::DX12).then(|| {
        let mut retry = descriptor.clone();
        retry.backend_options.dx12.shader_compiler = C::Fxc;
        retry
    })
}

#[cfg(windows)]
fn dynamic_dxc_path() -> Option<String> {
    let configured = std::env::var_os("MORF_DXCOMPILER_PATH").map(std::path::PathBuf::from);
    let adjacent = plugin_directory().map(|p| p.join("dxcompiler.dll"));
    [configured, adjacent]
        .into_iter()
        .flatten()
        .find_map(|path| {
            let path = if path.is_dir() {
                path.join("dxcompiler.dll")
            } else {
                path
            };
            path.is_file().then(|| path.to_string_lossy().into_owned())
        })
}

// current_exe() identifies the DAW, not the plugin DLL. Resolve this function's
// containing module without changing its loader reference count.
#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "query the plugin image containing this function"
)]
fn plugin_directory() -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleExW(
            flags: u32,
            address: *const u16,
            module: *mut *mut std::ffi::c_void,
        ) -> i32;
        fn GetModuleFileNameW(module: *mut std::ffi::c_void, path: *mut u16, size: u32) -> u32;
    }
    let mut module = std::ptr::null_mut();
    let mut path = vec![0u16; 32768];
    // SAFETY: FROM_ADDRESS interprets the pointer as an address within our
    // image. The module stays mapped during this call; path is writable.
    let length = unsafe {
        if GetModuleHandleExW(
            0x6,
            plugin_directory as *const () as *const u16,
            &mut module,
        ) == 0
        {
            return None;
        }
        GetModuleFileNameW(module, path.as_mut_ptr(), 32768) as usize
    };
    if length == 0 || length >= path.len() {
        return None;
    }
    let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(&path[..length]));
    path.parent().map(std::path::Path::to_path_buf)
}

// Opening every API eagerly loads GL/EGL even when Vulkan/Metal/DX12 succeeds.
// Keep the caller's enabled backends, but pay for the secondary APIs only on failure.
/// Earlier MORF kept crash markers in `gpu-trials`; nothing reads them now.
fn forget_gpu_trials() {
    #[cfg(not(target_arch = "wasm32"))]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let _ = std::fs::remove_dir_all(crate::diagnostics::directory().join("gpu-trials"));
        });
    }
}

fn try_backends<T>(
    enabled: morf_hal::Backends,
    mut open: impl FnMut(morf_hal::Backends) -> Result<T, String>,
) -> Result<T, String> {
    let mut errors = Vec::new();
    // One API at a time: even Instance::new may fault in a native loader.
    // Prefer Windows' native DX12 path before loading Vulkan; Metal stays first on macOS.
    for backends in backend_order().into_iter().filter(|b| enabled.contains(*b)) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| open(backends)));
        match result {
            Ok(Ok(host)) => return Ok(host),
            Ok(Err(error)) => errors.push(format!("{backends:?}: {error}")),
            Err(payload) => {
                let message = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("non-string panic payload");
                errors.push(format!(
                    "{backends:?}: GPU initialization panicked: {message}"
                ));
            }
        }
    }
    if errors.is_empty() {
        Err("no GPU backends enabled".into())
    } else {
        Err(errors.join("; "))
    }
}

fn backend_order() -> [morf_hal::Backends; 6] {
    backend_order_for(cfg!(windows))
}

fn backend_order_for(windows: bool) -> [morf_hal::Backends; 6] {
    use morf_hal::Backends as B;
    [
        B::METAL,
        if windows { B::DX12 } else { B::VULKAN },
        if windows { B::D3D11 } else { B::DX12 },
        if windows { B::VULKAN } else { B::D3D11 },
        B::BROWSER_WEBGPU,
        B::GL,
    ]
}

/// The surface size, or `None` when there is nothing to draw into: a
/// minimised window reports 0x0, and configuring a zero-sized surface is
/// invalid. The device's texture limit is applied where the size is used.
pub fn target_size(width: u32, height: u32) -> Option<(u32, u32)> {
    (width > 0 && height > 0).then_some((width, height))
}

/// MORF's alpha contract wants a non-sRGB UNORM target: the renderer writes
/// sRGB values, and an `_Srgb` surface would encode them a second time.
pub fn surface_format(formats: &[morf_hal::TextureFormat]) -> Option<morf_hal::TextureFormat> {
    formats.iter().copied().find(|f| {
        matches!(
            f,
            morf_hal::TextureFormat::Bgra8Unorm | morf_hal::TextureFormat::Rgba8Unorm
        )
    })
}

/// Whether CPU-only software rendering is forced by either the user toggle
/// (`morf_present::set_user_software_mode`) or the environment (`MORF_FORCE_CPU=1`
/// / `true`, or `MORF_RENDERER=cpu`). Needed on drivers such as proprietary NVIDIA
/// that ignore `LIBGL_ALWAYS_SOFTWARE=1`.
pub fn force_cpu() -> bool {
    morf_present::software_mode_enabled()
}

#[cfg(test)]
fn force_cpu_from(force_cpu: Option<&str>, renderer: Option<&str>) -> bool {
    force_cpu.is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        || renderer.is_some_and(|v| v.eq_ignore_ascii_case("cpu"))
}

/// Refuses a candidate whose driver crashed before ([`GpuStage::Sentinel`]);
/// otherwise guards its initialization against a crash.
fn enter_sentinel(
    sentinel: &morf_present::CrashSentinel,
    candidate: &mut AdapterDiagnostic,
) -> Result<Option<morf_present::SentinelGuard>, String> {
    let driver = driver_id(&candidate.adapter);
    if sentinel.is_tripped(&driver) {
        candidate.stage = GpuStage::Sentinel;
        return Err(format!(
            "per-driver crash sentinel tripped for {driver}; auto-falling back to CPU"
        ));
    }
    Ok(sentinel.enter(&driver, "gpu_init").ok())
}

/// The graphics API of a wgpu backend.
pub fn graphics_api(backend: morf_hal::Backend) -> morf_present::GraphicsApi {
    use morf_present::GraphicsApi as A;
    match backend {
        morf_hal::Backend::Vulkan => A::Vulkan,
        morf_hal::Backend::D3d11 => A::D3D11,
        morf_hal::Backend::Dx12 => A::D3D12,
        morf_hal::Backend::Metal => A::Metal,
        _ => A::Software,
    }
}

fn driver_id(info: &morf_hal::AdapterInfo) -> morf_present::DriverId {
    morf_present::DriverId::new(
        format!("{:?}", info.backend),
        info.vendor,
        info.device,
        format!("{}:{}", info.driver, info.driver_info),
    )
}

/// Prefer Mailbox (tear-free low latency) then Fifo / FifoRelaxed, falling back
/// to uncapped Immediate only when no vsynced mode is offered.
fn present_mode(modes: &[morf_hal::PresentMode]) -> morf_hal::PresentMode {
    use morf_hal::PresentMode as P;
    [P::Mailbox, P::Fifo, P::FifoRelaxed, P::Immediate]
        .into_iter()
        .find(|m| modes.contains(m))
        .unwrap_or(P::AutoVsync)
}

/// Whether a window shows what is behind it where the scene is not opaque.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Transparency {
    /// The surface's default: opaque wherever the platform offers that.
    #[default]
    Opaque,
    /// Composite with alpha, for a window over an OS blur (frosted glass)
    /// or with no backdrop at all. Falls back to [`Transparency::Opaque`]
    /// on a surface that cannot: see [`Host::translucent`].
    Translucent,
}

/// The alpha mode a surface offering `offered` is configured with for
/// `want`: premultiplied (what MORF paints) or else straight alpha when
/// translucent, and an offered opaque/inherited mode otherwise.
pub fn alpha_mode(
    offered: &[morf_hal::CompositeAlphaMode],
    want: Transparency,
) -> morf_hal::CompositeAlphaMode {
    use morf_hal::CompositeAlphaMode as A;
    let translucent = [A::PreMultiplied, A::PostMultiplied]
        .into_iter()
        .find(|m| offered.contains(m));
    let opaque = [A::Opaque, A::Inherit]
        .into_iter()
        .find(|mode| offered.contains(mode))
        .or_else(|| offered.first().copied())
        .unwrap_or(A::Auto);
    match want {
        Transparency::Translucent => translucent.unwrap_or(opaque),
        Transparency::Opaque => opaque,
    }
}

/// Whether a surface configured `mode` composites with alpha.
fn is_translucent(mode: morf_hal::CompositeAlphaMode) -> bool {
    use morf_hal::CompositeAlphaMode as A;
    matches!(mode, A::PreMultiplied | A::PostMultiplied)
}

/// What one [`Host::present`] did.
#[derive(Debug)]
pub enum Frame {
    /// The scene is on screen.
    Presented(EffectStats),
    /// Nothing reached the screen (no size, occluded, outdated, timed out,
    /// or the device was just rebuilt): paint the same scene next frame.
    Skipped,
    /// The screen already shows this scene under this transform and no
    /// texture changed: nothing was acquired or drawn. Not a retry.
    Current,
    /// The surface is gone. Make a new one from the same window, pass it to
    /// [`Host::replace_surface`], and paint again.
    SurfaceLost,
}

/// The initialization operation a candidate reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuStage {
    /// Surface formats, alpha modes, usages, or renderer limits are unsuitable.
    Capabilities,
    /// The driver refused the requested device.
    Device,
    /// The retained renderer could not create its resources.
    Renderer,
    /// Configuring the real window surface failed.
    Surface,
    /// The crash sentinel quarantined this adapter's driver.
    Sentinel,
    /// The complete candidate was installed.
    Ready,
}

/// One attempted adapter, including enough context to report driver failures.
#[derive(Clone, Debug)]
pub struct AdapterDiagnostic {
    pub adapter: morf_hal::AdapterInfo,
    pub supported_limits: morf_hal::Limits,
    pub requested_limits: morf_hal::Limits,
    pub stage: GpuStage,
    pub format: Option<morf_hal::TextureFormat>,
    pub alpha_mode: Option<morf_hal::CompositeAlphaMode>,
    pub failure: Option<String>,
}

/// Candidates in preference order: discrete, integrated, other, virtual, then
/// CPU; native Vulkan/Metal/DX12 precede GL within each type. Equal ranks keep
/// enumeration order. Every adapter is attempted at most once, including CPU.
/// Backends are constrained by the supplied instance's configuration.
#[derive(Clone, Debug, Default)]
pub struct GpuDiagnostics {
    pub candidates: Vec<AdapterDiagnostic>,
}

impl std::fmt::Display for GpuDiagnostics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.candidates.is_empty() {
            return f.write_str("no adapters enumerated by the configured instance");
        }
        for (i, candidate) in self.candidates.iter().enumerate() {
            if i != 0 {
                f.write_str("; ")?;
            }
            write!(
                f,
                "{} ({:?}, {:?}, vendor={:#06x}, device={:#06x}): {:?}",
                candidate.adapter.name,
                candidate.adapter.backend,
                candidate.adapter.device_type,
                candidate.adapter.vendor,
                candidate.adapter.device,
                candidate.stage
            )?;
            if let Some(error) = &candidate.failure {
                write!(f, ": {error}")?;
            }
        }
        Ok(())
    }
}

/// Run the finite candidate list once. The same policy is exercised without a
/// driver in tests; a failed preferred device must not hide working software.
fn select_candidate<A, T>(
    candidates: impl IntoIterator<Item = (A, AdapterDiagnostic)>,
    mut attempt: impl FnMut(A, &mut AdapterDiagnostic) -> Result<T, String>,
) -> Result<(T, GpuDiagnostics), HostError> {
    let mut diagnostics = GpuDiagnostics::default();
    for (adapter, mut candidate) in candidates {
        crate::diagnostics::gpu_candidate(
            "candidate_considered",
            "querying capabilities",
            &candidate.adapter,
        );
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            attempt(adapter, &mut candidate)
        }));
        match result {
            Ok(Ok(selected)) => {
                candidate.stage = GpuStage::Ready;
                diagnostics.candidates.push(candidate);
                let chosen = diagnostics.candidates.last().expect("selected candidate");
                crate::diagnostics::gpu_candidate("gpu_ready", "quad pass ready", &chosen.adapter);
                return Ok((selected, diagnostics));
            }
            Ok(Err(error)) => candidate.failure = Some(error),
            Err(payload) => {
                let message = crate::diagnostics::panic_message(&*payload);
                candidate.failure = Some(format!("panic: {message}"));
                crate::diagnostics::gpu_error("initialization_panic", message, &candidate.adapter);
            }
        }
        crate::diagnostics::gpu_candidate(
            "candidate_rejected",
            &format!(
                "{:?}: {}",
                candidate.stage,
                candidate.failure.as_deref().unwrap_or("unknown")
            ),
            &candidate.adapter,
        );
        diagnostics.candidates.push(candidate);
    }
    crate::diagnostics::error(
        "morf-vello",
        "initialization_failed",
        &diagnostics.to_string(),
    );
    Err(HostError::Initialization(diagnostics))
}

/// Device-wide callbacks outlive the host's old generation while callers
/// retain resources from it. Errors coalesce; each observer has its own cursor.
#[derive(Default)]
struct DeviceErrors {
    lost: AtomicBool,
    latest: Mutex<(u64, Option<String>)>,
}
impl DeviceErrors {
    fn record(&self, message: String) {
        let mut latest = self
            .latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        latest.0 = latest.0.wrapping_add(1);
        latest.1 = Some(message);
    }
    fn observe(&self, cursor: &mut u64) -> Option<String> {
        let latest = self
            .latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *cursor == latest.0 {
            return None;
        }
        *cursor = latest.0;
        latest.1.clone()
    }
}

/// Why a [`Host`] could not paint.
#[derive(Debug)]
pub enum HostError {
    /// Initialization failed before an adapter report was available.
    Unavailable {
        message: String,
        class: FailureClass,
    },
    /// Every candidate failed. Inspect the complete adapter/stage report.
    Initialization(GpuDiagnostics),
    /// No adapter can present to the surface.
    Adapter(morf_hal::RequestAdapterError),
    /// The adapter refused a device.
    Device(morf_hal::RequestDeviceError),
    /// The surface offers nothing MORF can paint into.
    Surface(&'static str),
    /// The renderer failed: creating it, resizing it, or a frame.
    Render(crate::effects::Error),
    /// Acquiring the surface texture failed validation. Acquiring again
    /// would fail the same way, so this is not a lost surface.
    Validation,
    /// Configuring or reconfiguring a surface failed without installing it.
    Configuration(String),
    /// The device was lost, and opening a new one failed with this. The
    /// next [`Host::present`] after a short wait tries again.
    DeviceLost(Box<HostError>),
}
impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable { message, .. } => f.write_str(message),
            Self::Initialization(report) => write!(f, "GPU initialization: {report}"),
            Self::Adapter(e) => write!(f, "GPU adapter: {e}"),
            Self::Device(e) => write!(f, "GPU device: {e}"),
            Self::Surface(s) => write!(f, "GPU surface: {s}"),
            Self::Render(e) => write!(f, "{e}"),
            Self::Validation => f.write_str("GPU surface texture failed validation"),
            Self::Configuration(error) => write!(f, "GPU surface configuration: {error}"),
            Self::DeviceLost(e) => write!(f, "rebuilding a lost device: {e}"),
        }
    }
}
impl std::error::Error for HostError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Adapter(error) => Some(error),
            Self::Device(error) => Some(error),
            Self::Render(error) => Some(error),
            Self::DeviceLost(error) => Some(&**error),
            _ => None,
        }
    }
}
impl HostError {
    pub fn failure_class(&self) -> FailureClass {
        match self {
            Self::Unavailable { class, .. } => *class,
            Self::Initialization(report)
                if report.candidates.iter().all(|c| {
                    matches!(
                        c.stage,
                        GpuStage::Capabilities | GpuStage::Renderer | GpuStage::Sentinel
                    )
                }) =>
            {
                FailureClass::Permanent
            }
            Self::Validation => FailureClass::Permanent,
            // Surface loss, allocation pressure and render/driver faults can
            // clear without restarting a DAW. Retry with the existing backoff.
            _ => FailureClass::Transient,
        }
    }
    /// Why the window falls back to CPU frames after this error.
    pub fn fallback_reason(&self) -> morf_present::FallbackReason {
        use morf_present::FallbackReason as R;
        match self {
            Self::Initialization(report)
                if report
                    .candidates
                    .iter()
                    .any(|c| c.stage == GpuStage::Sentinel) =>
            {
                R::DriverSentinelTripped
            }
            Self::Initialization(_) | Self::Adapter(_) | Self::Unavailable { .. } => {
                R::AdapterUnavailable
            }
            Self::DeviceLost(_) => R::DeviceLost,
            Self::Render(_) | Self::Validation => R::RenderFailed,
            Self::Device(_) | Self::Surface(_) | Self::Configuration(_) => R::InitializationFailed,
        }
    }
    /// Candidate failures, also when this error wraps a device-loss rebuild.
    pub fn diagnostics(&self) -> Option<&GpuDiagnostics> {
        match self {
            Self::Initialization(report) => Some(report),
            Self::DeviceLost(error) => error.diagnostics(),
            _ => None,
        }
    }
}

/// Everything that lives on one device, rebuilt whole when it is lost:
/// pipelines, atlases, weld textures and retained encodings die with it.
struct OnDevice {
    adapter: morf_hal::Adapter,
    device: morf_hal::Device,
    queue: morf_hal::Queue,
    config: morf_hal::SurfaceConfiguration,
    /// The renderer's exact physical size, matching the native surface.
    size: (u32, u32),
    renderer: GpuRenderer,
    /// Raised by wgpu's device-lost callback, on whatever thread wgpu calls it.
    errors: Arc<DeviceErrors>,
    diagnostics: GpuDiagnostics,
}

impl OnDevice {
    /// A device able to present to `surface` (any, headless), configured
    /// for it at `size`, and a renderer on it.
    fn open(
        instance: &morf_hal::Instance,
        surface: Option<&morf_hal::Surface<'_>>,
        size: (u32, u32),
        transparency: Transparency,
    ) -> Result<Self, HostError> {
        Self::open_filtered(instance, surface, size, transparency, &[])
    }

    fn open_filtered(
        instance: &morf_hal::Instance,
        surface: Option<&morf_hal::Surface<'_>>,
        size: (u32, u32),
        transparency: Transparency,
        excluded: &[(String, morf_hal::Backend)],
    ) -> Result<Self, HostError> {
        // Enumeration remains constrained by the instance's enabled backends
        // (including WGPU_BACKEND when its descriptor was built from env).
        let operation = crate::diagnostics::operation(
            "morf-vello",
            "enumerate_adapters",
            &format!(
                "size={size:?}; MORF {}; os={}; arch={}; panic_unwind={}",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS,
                std::env::consts::ARCH,
                cfg!(panic = "unwind")
            ),
            None,
        );
        forget_gpu_trials();
        let mut adapters: Vec<_> =
            pollster::block_on(instance.enumerate_adapters(morf_hal::Backends::all()))
                .into_iter()
                .map(|adapter| {
                    let info = adapter.get_info();
                    (adapter, info)
                })
                .collect();
        drop(operation);
        adapters.retain(|(_, info)| {
            let rejected = excluded
                .iter()
                .any(|(name, backend)| name == &info.name && *backend == info.backend);
            if rejected {
                crate::diagnostics::gpu_candidate(
                    "candidate_rejected",
                    "excluded after incompatible surface",
                    info,
                );
            }
            !rejected
        });
        adapters.sort_by_key(|(_, info)| adapter_rank(info));
        let candidates = adapters.into_iter().map(|(adapter, info)| {
            let candidate = AdapterDiagnostic {
                adapter: info,
                supported_limits: morf_hal::Limits::default(),
                requested_limits: morf_hal::Limits::default(),
                stage: GpuStage::Capabilities,
                format: None,
                alpha_mode: None,
                failure: None,
            };
            (adapter, candidate)
        });
        let (mut gpu, diagnostics) = select_candidate(candidates, |adapter, candidate| {
            Self::try_adapter(&adapter, surface, size, transparency, candidate)
        })?;
        gpu.diagnostics = diagnostics;
        Ok(gpu)
    }

    fn try_adapter(
        adapter: &morf_hal::Adapter,
        surface: Option<&morf_hal::Surface<'_>>,
        size: (u32, u32),
        transparency: Transparency,
        candidate: &mut AdapterDiagnostic,
    ) -> Result<Self, String> {
        // Before the first driver call: a crash while probing formats or the
        // surface must leave a marker, and a tripped driver is never queried.
        let _sentinel_guard =
            enter_sentinel(&morf_present::CrashSentinel::default_store(), candidate)?;
        candidate.supported_limits = adapter.limits();
        // The renderer needs WebGL2-class limits at the adapter's own texture
        // size (`selection::requested_limits`); an adapter below them is
        // refused. The device then asks for everything the adapter offers:
        // an app that borrows it (e.g. a spectrogram host) runs compute and
        // storage work the quad pass does not, and an adapter always grants
        // its own limits.
        validate_renderer_requirements(
            &candidate.adapter,
            &requested_limits(&candidate.supported_limits),
            &candidate.supported_limits,
        )?;
        candidate.requested_limits = candidate.supported_limits;
        selection::validate_texture_formats(adapter)?;
        let limit = candidate.requested_limits.max_texture_dimension_2d;
        let (width, height) = target_size(size.0.min(limit), size.1.min(limit)).unwrap_or((1, 1));
        let config = if let Some(surface) = surface {
            candidate.stage = GpuStage::Surface;
            initialization::surface_config(surface, adapter, (width, height), transparency)
                .map_err(|error| error.to_string())?
        } else {
            morf_hal::SurfaceConfiguration {
                usage: morf_hal::TextureUsages::RENDER_ATTACHMENT,
                format: morf_hal::TextureFormat::Rgba8Unorm,
                width,
                height,
                present_mode: morf_hal::PresentMode::Fifo,
                desired_maximum_frame_latency: 2,
                alpha_mode: morf_hal::CompositeAlphaMode::Auto,
                view_formats: Vec::new(),
            }
        };
        candidate.format = Some(config.format);
        candidate.alpha_mode = Some(config.alpha_mode);
        candidate.stage = GpuStage::Device;
        let operation = crate::diagnostics::operation(
            "morf-vello",
            "request_device",
            &format!("{candidate:?}"),
            Some(&candidate.adapter),
        );
        let (device, queue) =
            pollster::block_on(adapter.request_device(&morf_hal::DeviceDescriptor {
                label: Some("MORF retained renderer"),
                required_limits: candidate.requested_limits,
                required_features: adapter.features() & morf_hal::Features::PIPELINE_CACHE,
            }))
            .map_err(|e| e.to_string())?;
        drop(operation);
        let errors = Arc::new(DeviceErrors::default());
        let state = Arc::clone(&errors);
        let info = candidate.adapter.clone();
        device.set_device_lost_callback(move |reason, message| {
            // Destroyed is also delivered during orderly window teardown.
            if reason != morf_hal::DeviceLostReason::Destroyed {
                crate::diagnostics::gpu_error(
                    "device_lost",
                    &format!("{reason:?}: {message}"),
                    &info,
                );
            }
            state.record(format!("device lost ({reason:?}): {message}"));
            state.lost.store(true, Ordering::Release);
        });
        let state = Arc::clone(&errors);
        let info = candidate.adapter.clone();
        device.on_uncaptured_error(Arc::new(move |error| {
            eprintln!("morf-vello: uncaptured GPU error: {error}");
            crate::diagnostics::gpu_error("uncaptured_error", &error.to_string(), &info);
            state.record(error.to_string());
        }));
        candidate.stage = GpuStage::Renderer;
        let operation = crate::diagnostics::operation(
            "morf-vello",
            "create_renderer",
            &format!("format={:?}; size=({width},{height})", config.format),
            Some(&candidate.adapter),
        );
        let validation = device.push_error_scope(morf_hal::ErrorFilter::Validation);
        let memory = device.push_error_scope(morf_hal::ErrorFilter::OutOfMemory);
        let internal = device.push_error_scope(morf_hal::ErrorFilter::Internal);
        let renderer = pollster::block_on(GpuRenderer::new(
            &device,
            &queue,
            config.format,
            [width, height],
            Budget::default(),
        ));
        let scoped = [internal, memory, validation]
            .into_iter()
            .filter_map(|scope| pollster::block_on(scope.pop()))
            .map(|error| error.to_string())
            .collect::<Vec<_>>();
        drop(operation);
        if !scoped.is_empty() {
            return Err(scoped.join("; "));
        }
        let mut renderer = renderer.map_err(|e| e.to_string())?;
        renderer
            .set_straight_alpha(config.alpha_mode == morf_hal::CompositeAlphaMode::PostMultiplied);
        // Surface configuration is the last fallible initialization operation.
        // Failed candidates drop all pipelines/caches before trying the next.
        candidate.stage = GpuStage::Surface;
        if let Some(surface) = surface {
            configure(surface, &device, &config)?;
        }
        let _ = device.poll(morf_hal::PollType::Poll);
        if let Some(error) = errors.observe(&mut 0) {
            return Err(format!("device error during initialization: {error}"));
        }
        Ok(Self {
            adapter: adapter.clone(),
            device,
            queue,
            config,
            size: (width, height),
            renderer,
            errors,
            diagnostics: GpuDiagnostics::default(),
        })
    }

    fn lost(&self) -> bool {
        self.errors.lost.load(Ordering::Acquire)
    }

    /// [`OnDevice::lost`] after polling the device, which is where wgpu
    /// runs the lost callback: an idle window submits nothing that would.
    fn poll_lost(&self) -> bool {
        // A lost device errors here; the flag is what answers.
        let _ = self.device.poll(morf_hal::PollType::Poll);
        self.lost()
    }
}

/// Validation failures belong to this attempt, not the process-wide callback.
fn configure(
    surface: &morf_hal::Surface<'_>,
    device: &morf_hal::Device,
    config: &morf_hal::SurfaceConfiguration,
) -> Result<(), String> {
    let _operation = crate::diagnostics::operation(
        "morf-vello",
        "configure_surface",
        &format!("{config:?}"),
        None,
    );
    let validation = device.push_error_scope(morf_hal::ErrorFilter::Validation);
    let memory = device.push_error_scope(morf_hal::ErrorFilter::OutOfMemory);
    let internal = device.push_error_scope(morf_hal::ErrorFilter::Internal);
    let configured = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        surface.configure(device, config);
    }));
    let errors = [internal, memory, validation]
        .into_iter()
        .filter_map(|scope| pollster::block_on(scope.pop()))
        .map(|error| error.to_string())
        .collect::<Vec<_>>();
    if let Err(payload) = configured {
        let message = crate::diagnostics::panic_message(&*payload);
        return Err(format!("panic configuring surface: {message}"));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// A window's surface, the device painting it and the renderer.
pub struct Host {
    instance: morf_hal::Instance,
    // A weak static registry owns no GPU objects. The editor is the strong owner.
    shared: Option<Arc<initialization::Session>>,
    // None after a failed replacement; acquisition must wait for a new surface.
    surface: Option<morf_hal::Surface<'static>>,
    gpu: OnDevice,
    /// The size last asked for, in physical pixels: what a rebuilt device
    /// configures. `None` while there is nothing to draw into.
    wanted: Option<(u32, u32)>,
    retry: Retry,
    /// Bumped on every device rebuild: what lives on the old device is gone.
    generation: u64,
    /// What the caller asked for; a rebuilt device asks again.
    transparency: Transparency,
    /// Persist the first draw only; never do file I/O on steady animation frames.
    first_frame: bool,
}

impl Host {
    /// Open native APIs first, then secondary APIs if needed. `WGPU_BACKEND`
    /// remains an allowlist. The factory must drop each failed surface before
    /// creating another and keep its native window alive for the returned host.
    pub fn open_native(
        create: impl FnMut(
            morf_hal::Backends,
        ) -> Result<(morf_hal::Instance, morf_hal::Surface<'static>), String>,
        size: (u32, u32),
    ) -> Result<Self, String> {
        Self::open_native_with_transparency(create, size, Transparency::Opaque)
    }

    /// [`Self::open_native`] preserving a native window's transparency policy.
    pub fn open_native_with_transparency(
        mut create: impl FnMut(
            morf_hal::Backends,
        )
            -> Result<(morf_hal::Instance, morf_hal::Surface<'static>), String>,
        size: (u32, u32),
        transparency: Transparency,
    ) -> Result<Self, String> {
        let enabled = morf_hal::InstanceDescriptor::new_without_display_handle_from_env().backends
            & morf_hal::Instance::enabled_backend_features();
        try_backends(enabled, |backends| {
            let (instance, surface) = create(backends)?;
            Self::with_transparency(instance, surface, size, transparency)
                .map_err(|e| e.to_string())
        })
    }

    /// A device for `surface` and a renderer at `size` physical pixels.
    /// `surface` must come from `instance`.
    pub fn new(
        instance: morf_hal::Instance,
        surface: morf_hal::Surface<'static>,
        size: (u32, u32),
    ) -> Result<Self, HostError> {
        Self::with_transparency(instance, surface, size, Transparency::Opaque)
    }

    /// [`Host::new`] for a window that is `transparency`: a translucent
    /// one shows what the scene leaves uncovered or part-covered. The
    /// window itself must be able to (an ARGB visual on X11, a non-opaque
    /// layer on macOS, DirectComposition on Windows' DX12).
    pub fn with_transparency(
        instance: morf_hal::Instance,
        surface: morf_hal::Surface<'static>,
        size: (u32, u32),
        transparency: Transparency,
    ) -> Result<Self, HostError> {
        let gpu = OnDevice::open_filtered(&instance, Some(&surface), size, transparency, &[])?;
        Ok(Self {
            instance,
            shared: None,
            surface: Some(surface),
            gpu,
            wanted: target_size(size.0, size.1),
            retry: Retry::default(),
            generation: 0,
            transparency,
            first_frame: true,
        })
    }

    /// The surface composites with alpha: [`Transparency::Translucent`]
    /// was asked for and the surface offered a way to.
    pub fn translucent(&self) -> bool {
        is_translucent(self.gpu.config.alpha_mode)
    }

    /// The graphics API of the selected adapter.
    pub fn api(&self) -> morf_present::GraphicsApi {
        graphics_api(self.gpu.adapter.get_info().backend)
    }

    /// The instance the surface came from, for making a replacement.
    pub fn instance(&self) -> &morf_hal::Instance {
        &self.instance
    }

    /// The rendered size in physical pixels, matching the native surface.
    pub fn size(&self) -> (u32, u32) {
        self.gpu.size
    }

    /// The device and queue painting the surface, for textures a caller
    /// draws itself. Rebuilt on loss: check [`Host::generation`].
    pub fn device(&self) -> (&morf_hal::Device, &morf_hal::Queue) {
        (&self.gpu.device, &self.gpu.queue)
    }

    /// Bumped each time a lost device is rebuilt; anything made on the old
    /// [`Host::device`] must be made again.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Adapter attempts for the currently installed device generation.
    pub fn diagnostics(&self) -> &GpuDiagnostics {
        &self.gpu.diagnostics
    }

    /// Observe the latest uncaptured error or loss once per observer. Reset
    /// `cursor` to zero after [`Host::generation`] changes. Several errors
    /// between observations coalesce; callbacks never invoke application code.
    pub fn observe_gpu_error(&self, cursor: &mut u64) -> Option<String> {
        self.gpu.errors.observe(cursor)
    }

    /// Paint `texture` where the scene has an image texture `key`; see
    /// [`GpuRenderer::set_texture`]. The next present paints even if the
    /// scene did not change.
    pub fn set_texture(&mut self, key: u64, texture: &morf_hal::Texture) {
        self.gpu.renderer.set_texture(key, texture);
    }

    /// Frames the GPU pass refused and rasterised on the CPU, and why last;
    /// see [`GpuRenderer::fallback`].
    pub fn fallback(&self) -> &crate::effects::Fallback {
        self.gpu.renderer.fallback()
    }

    /// Forget the frame on screen: the next [`Host::present`] submits even
    /// an unchanged scene, on the GPU (a present pass of the retained frame
    /// texture), not through [`Host::present_with_overlay`]'s CPU raster.
    pub fn invalidate(&mut self) {
        self.gpu.renderer.invalidate();
    }

    /// The device was lost; the next [`Host::present`] rebuilds it. An idle
    /// window polls this so it does not wait for an event to find out: it
    /// polls the device, which is where wgpu runs its lost callback.
    pub fn device_lost(&self) -> bool {
        self.gpu.poll_lost()
    }

    /// Resize to `width` x `height` physical pixels, clamped to what the
    /// device holds. Zero hides: presents skip until a
    /// real size comes back.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), HostError> {
        self.wanted = target_size(width, height);
        let Some((width, height)) = self.wanted else {
            return Ok(());
        };
        let limit = self.gpu.device.limits().max_texture_dimension_2d;
        let (width, height) = (width.min(limit), height.min(limit));
        if (width, height) == self.size() {
            return Ok(());
        }
        // Some backends accept surface configuration on a destroyed device.
        // Its renderer resources are still invalid; let the host detach this
        // GPU before any resize or presentation uses them.
        if self.gpu.poll_lost() {
            let error = "device lost before resize".to_owned();
            crate::diagnostics::error("morf-vello", "resize_failed", &error);
            return Err(HostError::Configuration(error));
        }
        let OnDevice {
            device,
            config,
            size,
            renderer,
            ..
        } = &mut self.gpu;
        // Commit dimensions only after configuration succeeds. A failed resize
        // must retry, rather than comparing equal to a size never installed.
        let mut next = config.clone();
        (next.width, next.height) = (width, height);
        if let Some(surface) = &self.surface {
            // DXGI ResizeBuffers requires every old backbuffer view released.
            // The renderer caches the last output view to skip idle presents.
            renderer.invalidate();
            configure(surface, device, &next).map_err(|error| {
                crate::diagnostics::error("morf-vello", "resize_failed", &error);
                HostError::Configuration(error)
            })?;
        }
        renderer
            .resize([width, height])
            .map_err(HostError::Render)?;
        *size = (width, height);
        // The drawable and renderer must have the same physical extent. An
        // oversized GL framebuffer shifts its top-left image upward, while
        // Wayland surfaces take their dimensions from the submitted buffer.
        *config = next;
        Ok(())
    }

    /// Swap in a new surface for the same window after [`Frame::SurfaceLost`].
    /// It must come from [`Host::instance`]. Revalidates the adapter and changes
    /// [`Host::generation`] on success; re-upload external textures. Failures
    /// are logged and observable through [`Host::observe_gpu_error`]. Use
    /// [`Host::try_replace_surface`] to receive the full failure report.
    pub fn replace_surface(&mut self, surface: morf_hal::Surface<'static>) {
        if let Err(error) = self.try_replace_surface(surface) {
            self.gpu.errors.record(error.to_string());
            eprintln!("morf-vello: replacing GPU surface failed: {error}");
        }
    }

    /// Release the previous surface, then validate a replacement against every candidate.
    /// Success changes the device generation; re-upload external textures.
    /// Failure preserves the device and generation, but leaves no surface;
    /// presents return [`Frame::SurfaceLost`] until replacement succeeds.
    pub fn try_replace_surface(
        &mut self,
        surface: morf_hal::Surface<'static>,
    ) -> Result<(), HostError> {
        // EGL permits one configured window surface per native window. Wgpu
        // creates it during configure, so release the old swapchain first.
        // Cached output views must go before their swapchain (DXGI too).
        self.gpu.renderer.invalidate();
        self.surface = None;
        if self.shared.is_some() {
            let config = initialization::surface_config(
                &surface,
                &self.gpu.adapter,
                self.wanted.unwrap_or((1, 1)),
                self.transparency,
            )?;
            if let Err(error) = configure(&surface, &self.gpu.device, &config) {
                self.retry.fail(Instant::now(), FailureClass::Transient);
                return Err(HostError::Configuration(error));
            }
            self.gpu.renderer.set_surface_format(config.format);
            self.gpu
                .renderer
                .resize([config.width, config.height])
                .map_err(HostError::Render)?;
            self.gpu.renderer.invalidate();
            self.gpu.config = config;
            self.gpu.size = (self.gpu.config.width, self.gpu.config.height);
            self.surface = Some(surface);
            self.retry.reset();
            return Ok(());
        }
        let gpu = OnDevice::open(
            &self.instance,
            Some(&surface),
            self.wanted.unwrap_or((1, 1)),
            self.transparency,
        )
        .inspect_err(|error| self.retry.fail(Instant::now(), error.failure_class()))?;
        self.surface = Some(surface);
        self.gpu = gpu;
        self.generation = self.generation.wrapping_add(1);
        self.retry.reset();
        Ok(())
    }

    /// Paint `scene` under `xf` and present it. `Err` is a render or
    /// device-rebuild failure, not a lost surface; painting the same scene
    /// again would fail the same way.
    pub fn present(&mut self, scene: &ResolvedScene, xf: Affine) -> Result<Frame, HostError> {
        self.present_inner(scene, xf, None::<fn(&mut dyn Canvas)>)
            .inspect_err(|error| {
                crate::diagnostics::error("morf-vello", "present_failed", &error.to_string());
            })
    }

    /// [`Host::present`] with `overlay` drawn on top, never retained (see
    /// [`GpuRenderer::render_with_overlay`]: the frame is drawn on the CPU).
    pub fn present_with_overlay<F: FnOnce(&mut dyn Canvas)>(
        &mut self,
        scene: &ResolvedScene,
        xf: Affine,
        overlay: F,
    ) -> Result<Frame, HostError> {
        self.present_inner(scene, xf, Some(overlay))
            .inspect_err(|error| {
                crate::diagnostics::error("morf-vello", "present_failed", &error.to_string());
            })
    }

    fn present_inner<F: FnOnce(&mut dyn Canvas)>(
        &mut self,
        scene: &ResolvedScene,
        xf: Affine,
        overlay: Option<F>,
    ) -> Result<Frame, HostError> {
        use morf_hal::CurrentSurfaceTexture as Acquired;
        let Some(size) = self.wanted else {
            return Ok(Frame::Skipped);
        };
        if !self.retry.ready(Instant::now()) {
            return Ok(Frame::Skipped);
        }
        let Some(surface) = &self.surface else {
            return Ok(Frame::SurfaceLost);
        };
        if self.gpu.poll_lost() {
            if self.shared.is_some() {
                return Err(HostError::Unavailable {
                    message: "shared device lost; rebuilding off the window thread".into(),
                    class: FailureClass::Transient,
                });
            }
            let now = Instant::now();
            self.gpu.renderer.invalidate();
            match OnDevice::open(&self.instance, Some(surface), size, self.transparency) {
                Ok(gpu) => {
                    self.gpu = gpu;
                    self.generation = self.generation.wrapping_add(1);
                    self.first_frame = true;
                    self.retry.reset();
                    return Ok(Frame::Skipped);
                }
                Err(e) => {
                    self.retry.fail(now, e.failure_class());
                    return Err(HostError::DeviceLost(Box::new(e)));
                }
            }
        }
        // Callers may have logged a failed resize. Retry it before acquiring a
        // surface configured to a different extent than the retained renderer.
        self.resize(size.0, size.1)?;
        let Some(surface) = &self.surface else {
            return Ok(Frame::SurfaceLost);
        };
        let operation = self.first_frame.then(|| {
            crate::diagnostics::operation(
                "morf-vello",
                "first_frame",
                "first GPU frame completion was not confirmed",
                self.gpu
                    .diagnostics
                    .candidates
                    .iter()
                    .find(|c| c.stage == GpuStage::Ready)
                    .map(|c| &c.adapter),
            )
        });
        let OnDevice {
            device,
            queue,
            config,
            renderer,
            ..
        } = &mut self.gpu;
        if overlay.is_none() && renderer.is_current(scene, xf) {
            return Ok(Frame::Current);
        }
        let (frame, suboptimal) = match surface.get_current_texture() {
            Acquired::Success(frame) => (frame, false),
            Acquired::Suboptimal(frame) => (frame, true),
            Acquired::Outdated => {
                renderer.invalidate();
                configure(surface, device, config).map_err(HostError::Configuration)?;
                return Ok(Frame::Skipped);
            }
            Acquired::Occluded | Acquired::Timeout => return Ok(Frame::Skipped),
            Acquired::Lost => return Ok(Frame::SurfaceLost),
            Acquired::Validation => return Err(HostError::Validation),
        };
        let view = frame
            .texture
            .create_view(&morf_hal::TextureViewDescriptor::default());
        let stats = match match overlay {
            Some(draw) => renderer.render_with_overlay(scene, xf, &view, draw),
            None => renderer.render(scene, xf, &view),
        } {
            Ok(stats) => stats,
            Err(error) => return Err(HostError::Render(error)),
        };
        queue.present(frame);
        if suboptimal {
            // Reconfigure the swapchain for the next frame so a changed
            // surface transform/extent/DPI stops returning Suboptimal.
            renderer.invalidate();
            configure(surface, device, config).map_err(HostError::Configuration)?;
        }
        // Driver compilation can fault after submit returns, before work completes.
        if let Some(operation) = operation {
            queue.on_submitted_work_done(move || drop(operation));
        }
        if self.first_frame {
            crate::diagnostics::breadcrumb(
                "morf-vello",
                "frame_presented",
                "first frame submitted to the window surface",
            );
            self.first_frame = false;
        }
        Ok(Frame::Presented(stats))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf_scene::prelude::*;

    #[test]
    fn present_mode_prefers_mailbox_then_fifo_before_immediate() {
        use morf_hal::PresentMode as P;
        assert_eq!(
            present_mode(&[P::Immediate, P::Fifo, P::Mailbox]),
            P::Mailbox
        );
        assert_eq!(present_mode(&[P::Immediate, P::Fifo]), P::Fifo);
        assert_eq!(
            present_mode(&[P::Immediate, P::FifoRelaxed]),
            P::FifoRelaxed
        );
        assert_eq!(present_mode(&[P::Immediate]), P::Immediate);
        assert_eq!(present_mode(&[]), P::AutoVsync);
    }

    #[test]
    fn force_cpu_override_accepts_morf_force_cpu_and_morf_renderer() {
        assert!(!force_cpu_from(None, None));
        assert!(!force_cpu_from(Some("0"), Some("gpu")));
        assert!(force_cpu_from(Some("1"), None));
        assert!(force_cpu_from(Some("true"), None));
        assert!(force_cpu_from(Some("TRUE"), None));
        assert!(force_cpu_from(None, Some("cpu")));
        assert!(force_cpu_from(None, Some("CPU")));
    }

    #[test]
    fn transient_retries_double_to_a_cap_and_permanent_failures_require_reset() {
        let now = Instant::now();
        let mut retry = Retry::default();
        for milliseconds in [250, 500, 1000, 2000, 4000, 8000, 8000] {
            retry.fail(now, FailureClass::Transient);
            assert_eq!(
                retry.deadline(),
                Some(now + Duration::from_millis(milliseconds))
            );
            assert!(!retry.ready(now));
            assert!(retry.ready(now + Duration::from_millis(milliseconds)));
        }
        retry.fail(now, FailureClass::Permanent);
        assert!(!retry.ready(now + Duration::from_secs(3600)));
        retry.reset();
        assert!(retry.ready(now));
    }

    #[test]
    fn capability_failures_are_sticky_but_configuration_and_loss_are_transient() {
        assert_eq!(
            HostError::Initialization(GpuDiagnostics::default()).failure_class(),
            FailureClass::Permanent
        );
        assert_eq!(
            HostError::Configuration("view not mapped yet".into()).failure_class(),
            FailureClass::Transient
        );
        assert_eq!(
            HostError::DeviceLost(Box::new(HostError::Validation)).failure_class(),
            FailureClass::Transient
        );
        assert_eq!(
            HostError::Render(crate::effects::Error::Render("driver fault".into())).failure_class(),
            FailureClass::Transient
        );
    }

    #[test]
    fn requested_limits_keep_the_adapters_texture_size_and_ask_no_storage() {
        let supported = morf_hal::Limits {
            max_texture_dimension_2d: 16384,
            ..morf_hal::Limits::default()
        };
        let requested = requested_limits(&supported);
        assert_eq!(requested.max_texture_dimension_2d, 16384);
        assert!(requested.check_limits(&supported));
        assert!(requested.check_limits(
            &morf_hal::Limits::downlevel_webgl2_defaults().using_resolution(supported)
        ));
    }

    #[test]
    fn native_backends_are_lazy_and_preserve_the_allowlist() {
        use morf_hal::Backends as B;
        let mut tried = Vec::new();
        assert_eq!(
            try_backends(B::VULKAN | B::GL, |b| {
                tried.push(b);
                Ok(42)
            }),
            Ok(42)
        );
        assert_eq!(tried, [B::VULKAN]);
        tried.clear();
        assert_eq!(
            try_backends(B::VULKAN | B::GL, |b| {
                tried.push(b);
                if b == B::GL {
                    Ok(42)
                } else {
                    Err("no surface".into())
                }
            }),
            Ok(42)
        );
        assert_eq!(tried, [B::VULKAN, B::GL]);
        let error = try_backends::<()>(B::VULKAN, |_| Err("no surface".into())).unwrap_err();
        assert!(error.contains("no surface"));
        assert!(try_backends::<()>(B::empty(), |_| panic!("must not run")).is_err());
        assert!(
            try_backends::<()>(B::VULKAN, |_| panic!("shader diagnostic"))
                .unwrap_err()
                .contains("shader diagnostic")
        );
        assert_eq!(
            try_backends(B::VULKAN | B::GL, |b| {
                if b == B::VULKAN {
                    panic!("bad driver")
                }
                Ok(42)
            }),
            Ok(42)
        );
    }

    #[test]
    fn zero_is_nothing_to_draw_into() {
        assert_eq!(target_size(0, 600), None);
        assert_eq!(target_size(800, 0), None);
        assert_eq!(target_size(70_000, 600), Some((70_000, 600)));
    }

    #[test]
    fn the_surface_format_is_never_srgb() {
        use morf_hal::TextureFormat as F;
        assert_eq!(
            surface_format(&[F::Bgra8UnormSrgb, F::Bgra8Unorm]),
            Some(F::Bgra8Unorm)
        );
        assert_eq!(surface_format(&[F::Rgba8UnormSrgb]), None);
    }

    /// Translucent takes premultiplied, else straight alpha, else stays
    /// opaque; opaque is wgpu's `Auto` as it always was, even where a
    /// translucent mode is on offer.
    #[test]
    fn the_alpha_mode_follows_what_the_surface_offers() {
        use Transparency::*;
        use morf_hal::CompositeAlphaMode as A;
        let vulkan_x11 = [A::PreMultiplied, A::Inherit];
        let metal = [A::Opaque, A::PostMultiplied];
        let dx12_hwnd = [A::Opaque];
        assert_eq!(alpha_mode(&vulkan_x11, Translucent), A::PreMultiplied);
        assert_eq!(alpha_mode(&metal, Translucent), A::PostMultiplied);
        assert_eq!(alpha_mode(&dx12_hwnd, Translucent), A::Opaque);
        assert_eq!(alpha_mode(&vulkan_x11, Opaque), A::Inherit);
        assert_eq!(alpha_mode(&metal, Opaque), A::Opaque);
        assert_eq!(alpha_mode(&dx12_hwnd, Opaque), A::Opaque);
        assert!(is_translucent(A::PreMultiplied) && is_translucent(A::PostMultiplied));
        assert!(!is_translucent(A::Auto) && !is_translucent(A::Inherit));
        assert_eq!(Transparency::default(), Opaque);
    }

    #[test]
    fn present_mode_follows_the_platform() {
        use morf_hal::PresentMode as P;
        assert_eq!(present_mode(&[P::Fifo, P::FifoRelaxed]), P::Fifo);
        assert_eq!(present_mode(&[P::Fifo, P::Immediate]), P::Fifo);
        assert_eq!(present_mode(&[P::Fifo, P::Mailbox]), P::Mailbox);
        assert_eq!(
            present_mode(&[P::FifoRelaxed, P::Immediate]),
            P::FifoRelaxed
        );
        assert_eq!(present_mode(&[P::Fifo]), P::Fifo);
        assert_eq!(present_mode(&[P::Immediate]), P::Immediate);
        assert_eq!(present_mode(&[]), P::AutoVsync);
    }

    fn adapter_info(
        name: &str,
        device_type: morf_hal::DeviceType,
        backend: morf_hal::Backend,
    ) -> morf_hal::AdapterInfo {
        let mut info = morf_hal::AdapterInfo::new(device_type, backend);
        info.name = name.into();
        info.vendor = 0x1002;
        info.device = 1;
        info
    }

    #[test]
    fn non_validation_runtime_faults_recover_without_a_restart() {
        assert_eq!(
            HostError::Surface("temporary").failure_class(),
            FailureClass::Transient
        );
        assert_eq!(
            HostError::Render(crate::effects::Error::Render("driver fault".into())).failure_class(),
            FailureClass::Transient
        );
        assert_eq!(
            HostError::Validation.failure_class(),
            FailureClass::Permanent
        );
    }
    #[test]
    fn windows_tries_dx12_before_loading_vulkan_and_honors_backend_override() {
        use morf_hal::Backends as B;
        assert_eq!(
            backend_order_for(true)[..4],
            [B::METAL, B::DX12, B::D3D11, B::VULKAN]
        );
        assert_eq!(
            backend_order_for(false)[..3],
            [B::METAL, B::VULKAN, B::DX12]
        );
        // A Vulkan-only allowlist never opens DX12, on any host platform.
        let mut tried = Vec::new();
        let _ = try_backends(B::VULKAN, |backend| {
            tried.push(backend);
            Ok(())
        });
        assert_eq!(tried, [B::VULKAN]);
        // WGPU_BACKEND=d3d11 alone still has a backend to try.
        let mut tried = Vec::new();
        let _ = try_backends::<()>(B::D3D11, |backend| {
            tried.push(backend);
            Err("fixture".into())
        });
        assert_eq!(tried, [B::D3D11]);
    }
    #[cfg(any(feature = "wgpu", not(target_os = "linux")))]
    #[test]
    fn implicit_dxc_retries_dx12_once_with_fxc() {
        use morf_hal::wgpu::Dx12Compiler as C;
        let mut dx12 = morf_hal::InstanceDescriptor::from_env();
        dx12.backends = morf_hal::Backends::DX12;
        for dxc in [
            C::StaticDxc,
            C::DynamicDxc {
                dxc_path: "dxcompiler.dll".into(),
            },
        ] {
            dx12.backend_options.dx12.shader_compiler = dxc;
            let retry = dx12_fxc_retry_for(&dx12, false).expect("implicit DXC retries");
            assert!(matches!(retry.backend_options.dx12.shader_compiler, C::Fxc));
            assert_eq!(retry.backends, dx12.backends);
            // An explicit WGPU_DX12_COMPILER is the user's choice.
            assert!(dx12_fxc_retry_for(&dx12, true).is_none());
            // Only a DX12 attempt recompiles.
            let mut other = dx12.clone();
            other.backends = morf_hal::Backends::VULKAN;
            assert!(dx12_fxc_retry_for(&other, false).is_none());
            // FXC itself has nothing to fall back to.
            assert!(dx12_fxc_retry_for(&retry, false).is_none());
        }
    }
    #[test]
    fn downlevel_gl_is_accepted_and_short_limits_are_not() {
        let info = adapter_info(
            "GL",
            morf_hal::DeviceType::DiscreteGpu,
            morf_hal::Backend::Gl,
        );
        let downlevel = morf_hal::Limits::downlevel_webgl2_defaults();
        let requested = requested_limits(&downlevel);
        assert!(validate_renderer_requirements(&info, &requested, &downlevel).is_ok());
        let short = morf_hal::Limits {
            max_vertex_attributes: 8,
            ..downlevel
        };
        assert!(
            validate_renderer_requirements(&info, &requested, &short)
                .unwrap_err()
                .contains("renderer limits")
        );
    }

    #[test]
    fn stable_candidate_priority_keeps_software_fallback_and_prefers_native_backends() {
        use morf_hal::{Backend as B, DeviceType as D};
        let mut candidates = [
            adapter_info("software", D::Cpu, B::Vulkan),
            adapter_info("integrated", D::IntegratedGpu, B::Vulkan),
            adapter_info("discrete GL", D::DiscreteGpu, B::Gl),
            adapter_info("first discrete", D::DiscreteGpu, B::Vulkan),
            adapter_info("second discrete", D::DiscreteGpu, B::Vulkan),
        ];
        candidates.sort_by_key(adapter_rank);
        assert_eq!(
            candidates.map(|info| info.name),
            [
                "first discrete",
                "second discrete",
                "discrete GL",
                "integrated",
                "software"
            ]
        );
    }

    #[test]
    fn failures_and_driver_panics_try_each_candidate_once_until_software_works() {
        let candidates = [
            morf_hal::DeviceType::DiscreteGpu,
            morf_hal::DeviceType::IntegratedGpu,
            morf_hal::DeviceType::Cpu,
        ];
        let candidates = candidates.into_iter().enumerate().map(|(i, device_type)| {
            (
                i,
                AdapterDiagnostic {
                    adapter: adapter_info("candidate", device_type, morf_hal::Backend::Vulkan),
                    supported_limits: morf_hal::Limits::default(),
                    requested_limits: morf_hal::Limits::default(),
                    stage: GpuStage::Capabilities,
                    format: None,
                    alpha_mode: None,
                    failure: None,
                },
            )
        });
        let mut attempts = Vec::new();
        let (chosen, report) = select_candidate(candidates, |i, candidate| {
            attempts.push(i);
            candidate.stage = GpuStage::Device;
            match i {
                0 => Err("preferred device refused".into()),
                1 => panic!("driver failed"),
                _ => Ok(i),
            }
        })
        .unwrap();
        assert_eq!(chosen, 2);
        assert_eq!(attempts, [0, 1, 2]);
        assert_eq!(
            report.candidates[0].failure.as_deref(),
            Some("preferred device refused")
        );
        assert_eq!(
            report.candidates[1].failure.as_deref(),
            Some("panic: driver failed")
        );
        assert_eq!(report.candidates[2].stage, GpuStage::Ready);
        assert!(report.candidates[2].failure.is_none());
    }

    #[test]
    fn a_quarantined_driver_reports_a_sentinel_fallback() {
        let dir = std::env::temp_dir().join(format!("morf-vello-sentinel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sentinel = morf_present::CrashSentinel::new(dir.clone());
        let mut candidate = AdapterDiagnostic {
            adapter: adapter_info(
                "quarantined",
                morf_hal::DeviceType::DiscreteGpu,
                morf_hal::Backend::Vulkan,
            ),
            supported_limits: morf_hal::Limits::default(),
            requested_limits: morf_hal::Limits::default(),
            stage: GpuStage::Surface,
            format: None,
            alpha_mode: None,
            failure: None,
        };
        assert!(enter_sentinel(&sentinel, &mut candidate).unwrap().is_some());
        sentinel
            .trip(&driver_id(&candidate.adapter), "test crash")
            .unwrap();
        let Err(error) = enter_sentinel(&sentinel, &mut candidate) else {
            panic!("a tripped driver is refused");
        };
        assert_eq!(candidate.stage, GpuStage::Sentinel);
        candidate.failure = Some(error);
        let report = GpuDiagnostics {
            candidates: vec![candidate],
        };
        let error = HostError::Initialization(report);
        assert_eq!(
            error.fallback_reason(),
            morf_present::FallbackReason::DriverSentinelTripped
        );
        assert_eq!(error.failure_class(), FailureClass::Permanent);
        let mut state = morf_present::PresentationState::default();
        state.record_fallback(Some(error.fallback_reason()));
        assert!(state.driver_sentinel_tripped);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn initialization_reports_keep_failed_adapter_stages_through_device_loss() {
        let report = GpuDiagnostics {
            candidates: vec![AdapterDiagnostic {
                adapter: adapter_info(
                    "preferred",
                    morf_hal::DeviceType::DiscreteGpu,
                    morf_hal::Backend::Vulkan,
                ),
                supported_limits: morf_hal::Limits::default(),
                requested_limits: morf_hal::Limits::default(),
                stage: GpuStage::Device,
                format: Some(morf_hal::TextureFormat::Bgra8Unorm),
                alpha_mode: Some(morf_hal::CompositeAlphaMode::Auto),
                failure: Some("driver refused device".into()),
            }],
        };
        let error = HostError::DeviceLost(Box::new(HostError::Initialization(report)));
        let message = error.to_string();
        assert!(
            message.contains("preferred")
                && message.contains("Vulkan")
                && message.contains("driver refused device")
        );
        assert_eq!(
            error.diagnostics().unwrap().candidates[0].stage,
            GpuStage::Device
        );
        assert!(
            HostError::Initialization(GpuDiagnostics::default())
                .to_string()
                .contains("no adapters")
        );
    }

    #[test]
    fn callback_errors_are_observed_independently_and_coalesce_without_consuming() {
        let errors = DeviceErrors::default();
        let (mut a, mut b) = (0, 0);
        assert_eq!(errors.observe(&mut a), None);
        errors.record("first".into());
        assert_eq!(errors.observe(&mut a).as_deref(), Some("first"));
        assert_eq!(errors.observe(&mut a), None);
        errors.record("second".into());
        errors.record("last".into());
        assert_eq!(errors.observe(&mut a).as_deref(), Some("last"));
        assert_eq!(errors.observe(&mut b).as_deref(), Some("last"));
    }

    /// A real loss, not a flag flipped by hand: `Device::destroy` fires the
    /// lost callback, and a device opened again renders.
    #[test]
    #[ignore = "requires a native adapter"]
    fn a_destroyed_device_is_seen_and_a_new_one_renders() {
        let instance = morf_hal::Instance::new(
            morf_hal::InstanceDescriptor::new_without_display_handle_from_env(),
        );
        let gpu = OnDevice::open(&instance, None, (16, 16), Transparency::Opaque)
            .expect("native adapter");
        eprintln!("{}", gpu.diagnostics);
        assert_eq!(
            gpu.diagnostics.candidates.last().unwrap().stage,
            GpuStage::Ready
        );
        assert!(!gpu.lost());
        gpu.device.destroy();
        assert!(gpu.poll_lost(), "loss unseen");
        assert!(gpu.errors.observe(&mut 0).unwrap().contains("device lost"));
        let mut gpu2 = OnDevice::open(&instance, None, (16, 16), Transparency::Opaque).unwrap();
        assert_ne!(gpu2.device, gpu.device);
        let target = gpu2.device.create_texture(&morf_hal::TextureDescriptor {
            label: None,
            size: morf_hal::Extent3d {
                width: 16,
                height: 16,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: morf_hal::TextureDimension::D2,
            format: morf_hal::TextureFormat::Rgba8Unorm,
            usage: morf_hal::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let scope = gpu2
            .device
            .push_error_scope(morf_hal::ErrorFilter::Validation);
        let root = block(16., 16.).fill(Role::Primary);
        let scene = resolve(&SceneSpec::new(root).offered(Size::new(16., 16.))).unwrap();
        let view = target.create_view(&morf_hal::TextureViewDescriptor::default());
        gpu2.renderer
            .render(&scene, Affine::IDENTITY, &view)
            .unwrap();
        assert!(pollster::block_on(scope.pop()).is_none());
        assert!(!gpu2.lost());
    }

    #[test]
    #[ignore = "requires a native adapter"]
    fn a_failed_replacement_state_requires_a_surface_before_presenting() {
        let instance = morf_hal::Instance::new(
            morf_hal::InstanceDescriptor::new_without_display_handle_from_env(),
        );
        let gpu = OnDevice::open(&instance, None, (16, 16), Transparency::Opaque)
            .expect("native adapter");
        // A replacement failure retains the existing device and generation,
        // but has released the previous surface. Do not acquire or rebuild a
        // device until the caller supplies a new surface.
        let mut host = Host {
            instance,
            shared: None,
            surface: None,
            gpu,
            wanted: Some((16, 16)),
            retry: Retry::default(),
            generation: 4,
            transparency: Transparency::Opaque,
            first_frame: true,
        };
        let root = block(16., 16.).fill(Role::Primary);
        let scene = resolve(&SceneSpec::new(root).offered(Size::new(16., 16.))).unwrap();
        assert!(matches!(
            host.present(&scene, Affine::IDENTITY),
            Ok(Frame::SurfaceLost)
        ));
        host.retry.fail(Instant::now(), FailureClass::Transient);
        assert!(matches!(
            host.present(&scene, Affine::IDENTITY),
            Ok(Frame::Skipped)
        ));
        host.retry.reset();
        host.gpu.device.destroy();
        assert!(matches!(
            host.present(&scene, Affine::IDENTITY),
            Ok(Frame::SurfaceLost)
        ));
        assert_eq!(
            host.generation(),
            4,
            "missing surface cannot trigger a device rebuild"
        );
    }
}
