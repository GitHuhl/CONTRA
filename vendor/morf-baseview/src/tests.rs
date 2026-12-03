//! Event translation checks and an opt-in native presentation regression.
use super::*;
use keyboard_types::{Code, Key as HostKey, KeyState, NamedKey};
use morf::Ui;
use morf::host::NativeKey;
use morf::prelude::Key;
use morf::prelude::{El, Input, knob};

/// WGPU_BACKEND=metal on Linux exercises automatic fallback. Otherwise this
/// forces CPU on the handler, without changing process environment in tests.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires an X11 display"]
fn native_cpu_fallback_presents_and_reopens() {
    cpu_presentation_fixture(false, false);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a live X11 display and graphics driver"]
fn native_resize_failure_falls_back_and_presents() {
    // The shared GPU session uses native backends only; under WGPU_BACKEND=gl
    // the editor is CPU for good and there is no GPU resize to fail.
    if (morf::vello::host::instance_descriptor().backends & morf_hal::Backends::PRIMARY).is_empty()
    {
        eprintln!("SKIPPED: no native GPU backend enabled by WGPU_BACKEND");
        return;
    }
    cpu_presentation_fixture(true, false);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a live X11 display and graphics driver; exercises the >1M pixel startup placeholder"]
fn native_large_resize_failure_recovers_full_scene() {
    if (morf::vello::host::instance_descriptor().backends & morf_hal::Backends::PRIMARY).is_empty()
    {
        return;
    }
    cpu_presentation_fixture(true, true);
}

#[cfg(target_os = "linux")]
fn cpu_presentation_fixture(resize_failure: bool, large: bool) {
    use morf::prelude::*;
    use std::sync::mpsc::{Sender, channel};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt, ImageFormat};

    struct Green {
        size: (u32, u32),
    }
    impl View for Green {
        fn build(&mut self, _: &mut Ui, _: &Input) -> El {
            // A foreground child distinguishes a full scene from startup background-only pixels.
            col![
                block(self.size.0 as f32, 40.).fill(Color::srgb(0., 0., 1.)),
                block(self.size.0 as f32, self.size.1 as f32 - 40.).fill(Color::srgb(0., 1., 0.)),
            ]
            .fill(Color::srgb(0., 1., 0.))
        }
        fn changed(&mut self) -> bool {
            false
        }
        fn request_resize(&mut self, _: u32, _: u32) -> bool {
            false
        }
    }
    struct Probe {
        handler: RefCell<Handler<Green>>,
        cx: WindowContext,
        phase: std::cell::Cell<u8>,
        traced: std::cell::Cell<u8>,
        exposed: std::cell::Cell<bool>,
        resize_failure: bool,
        initial: (u32, u32),
        resized: (u32, u32),
        recovered_size: std::cell::Cell<(u32, u32)>,
        result: RefCell<Option<Sender<Result<(), String>>>>,
    }
    impl WindowHandler for Probe {
        fn on_frame(&self) -> Result<(), HandlerError> {
            if self.traced.replace(self.phase.get()) != self.phase.get() {
                eprintln!(
                    "native CPU recovery phase {}: {:?}",
                    self.phase.get(),
                    self.handler.borrow().requests.presentation()
                );
            }
            if self.phase.get() == 0 {
                let result = (|| {
                    let mut handler = self.handler.borrow_mut();
                    handler.tick(&self.cx);
                    if self.resize_failure {
                        let presented = handler
                            .requests
                            .presentation()
                            .ok_or("missing initial GPU presentation")?;
                        // CPU pixels come first; wait for staged GPU handover
                        // instead of assuming driver initialization on first tick.
                        if presented.software {
                            if handler.software_only {
                                return Err("GPU initialization permanently disabled".into());
                            }
                            return Ok(false);
                        }
                        if presented.size != self.initial {
                            return Err("fixture did not establish the correct GPU extent".into());
                        }
                        handler.requests.resize(self.resized.0, self.resized.1);
                        handler.tick(&self.cx);
                        let gpu = handler.gpu.as_ref().ok_or("missing initial GPU")?;
                        // Lose the device before X11 acknowledges the requested resize.
                        gpu.device().0.destroy();
                        let deadline = Instant::now() + Duration::from_secs(2);
                        while !gpu.device_lost() && Instant::now() < deadline {
                            let _ = gpu.device().0.poll(morf_hal::PollType::Poll);
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        if !gpu.device_lost() {
                            return Err("destroyed GPU device loss was not observed".into());
                        }
                    }
                    Ok(true)
                })();
                if matches!(result, Ok(false)) {
                    return Ok(());
                }
                let result = result.map(|_| ());
                if result.is_err() {
                    if let Some(send) = self.result.borrow_mut().take() {
                        let _ = send.send(result);
                    }
                    return Ok(());
                }
                // Baseview flushes its X11 connection after this callback.
                self.phase.set(if self.resize_failure { 4 } else { 1 });
                return Ok(());
            }
            if self.phase.get() == 4 {
                let mut handler = self.handler.borrow_mut();
                // A WM can constrain the request (XWayland here uses 200x161).
                // Verify the acknowledged native extent, not our requested one.
                if handler.driver.size() == self.initial {
                    return Ok(());
                }
                self.recovered_size.set(handler.driver.size());
                handler.tick(&self.cx);
                if (handler.gpu.is_some()
                    || handler.software.is_some()
                    || handler.software_only
                    || !handler.unpainted)
                    && let Some(send) = self.result.borrow_mut().take()
                {
                    let _ = send.send(Err(format!(
                        "resize failure did not detach GPU for transient CPU recovery: gpu={}, cpu={}, software_only={}, unpainted={}",
                        handler.gpu.is_some(),
                        handler.software.is_some(),
                        handler.software_only,
                        handler.unpainted,
                    )));
                }
                self.phase.set(6);
                return Ok(());
            }
            if self.phase.get() == 6 {
                let mut handler = self.handler.borrow_mut();
                handler.tick(&self.cx);
                if let Some(presented) = handler.requests.presentation()
                    && presented.software
                    && presented.size == handler.driver.size()
                {
                    self.recovered_size.set(presented.size);
                    self.phase.set(1);
                }
                // The present writes to baseview's borrowed X connection.
                // Return so its post-callback flush runs before native readback.
                return Ok(());
            }
            if self.phase.get() == 5 {
                let mut handler = self.handler.borrow_mut();
                handler.tick(&self.cx);
                if let Some(presented) = handler.requests.presentation()
                    && !presented.software
                    && presented.size == self.recovered_size.get()
                    && handler.gpu.as_ref().is_some_and(|gpu| gpu.generation() > 1)
                    && let Some(send) = self.result.borrow_mut().take()
                {
                    let _ = send.send(Ok(()));
                }
                return Ok(());
            }
            if self.phase.get() == 2 {
                if self.exposed.get() {
                    self.handler.borrow_mut().tick(&self.cx);
                    self.phase.set(3);
                }
                return Ok(());
            }
            let Some(send) = self.result.borrow_mut().take() else {
                return Ok(());
            };
            let result = (|| {
                let mut handler = self.handler.borrow_mut();
                handler.tick(&self.cx);
                if handler.gpu.is_some() || handler.software.is_none() || handler.unpainted {
                    return Err("expected a successfully presented CPU fallback".into());
                }
                let expected = if self.resize_failure {
                    self.recovered_size.get()
                } else {
                    self.initial
                };
                let presented = handler
                    .requests
                    .presentation()
                    .ok_or("no CPU presentation")?;
                if !presented.software
                    || presented.size != expected
                    || (self.resize_failure && presented.frames < 2)
                {
                    return Err("CPU presentation did not use the recovered extent".into());
                }
                let window = handler.requests.x11_window().ok_or("no X11 window")?;
                let (connection, _) = x11rb::rust_connection::RustConnection::connect(None)
                    .map_err(|e| e.to_string())?;
                let visual_id = connection
                    .get_window_attributes(window)
                    .map_err(|e| e.to_string())?
                    .reply()
                    .map_err(|e| e.to_string())?
                    .visual;
                let visual = connection
                    .setup()
                    .roots
                    .iter()
                    .flat_map(|s| &s.allowed_depths)
                    .flat_map(|d| &d.visuals)
                    .find(|v| v.visual_id == visual_id)
                    .ok_or("missing visual")?;
                let geometry = connection
                    .get_geometry(window)
                    .map_err(|e| e.to_string())?
                    .reply()
                    .map_err(|e| e.to_string())?;
                if (u32::from(geometry.width), u32::from(geometry.height)) != expected {
                    return Err("native window did not use the recovered extent".into());
                }
                let depth = geometry.depth;
                let deadline = Instant::now() + Duration::from_secs(1);
                loop {
                    let pixels = connection
                        .get_image(ImageFormat::Z_PIXMAP, window, 20, 20, 1, 1, u32::MAX)
                        .map_err(|e| e.to_string())?
                        .reply()
                        .map_err(|e| e.to_string())?;
                    let bytes: [u8; 4] = pixels
                        .data
                        .get(..4)
                        .ok_or("expected 32-bit native pixel")?
                        .try_into()
                        .unwrap();
                    let pixel = if connection.setup().image_byte_order
                        == x11rb::protocol::xproto::ImageOrder::LSB_FIRST
                    {
                        u32::from_le_bytes(bytes)
                    } else {
                        u32::from_be_bytes(bytes)
                    };
                    if pixel & visual.blue_mask == visual.blue_mask
                        && pixel & (visual.red_mask | visual.green_mask) == 0
                    {
                        if depth == 32 && pixel >> 24 != 255 {
                            return Err(
                                "CPU window pixels are transparent to the compositor".into()
                            );
                        }
                        break;
                    }
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "CPU pixel phase {} was {:?}; status {:?}",
                            self.phase.get(),
                            pixels.data,
                            handler.requests.presentation()
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                // A settled tick must not ask for another UI resolve/presentation.
                let frame = handler.driver.last_frame();
                handler.tick(&self.cx);
                if !self.resize_failure
                    && (handler.driver.last_frame() != frame || handler.unpainted)
                {
                    return Err("idle CPU editor did work".into());
                }
                if self.phase.get() == 1 {
                    // Erase the native pixels and request an actual X11 Expose.
                    connection
                        .clear_area(true, window, 0, 0, 0, 0)
                        .map_err(|e| e.to_string())?
                        .check()
                        .map_err(|e| e.to_string())?;
                }
                Ok(())
            })();
            if result.is_ok() && self.phase.get() == 1 {
                self.phase.set(2);
                *self.result.borrow_mut() = Some(send);
                return Ok(());
            }
            if result.is_ok() && self.resize_failure {
                self.phase.set(5);
                *self.result.borrow_mut() = Some(send);
                return Ok(());
            }
            let _ = send.send(result);
            Ok(())
        }
        fn resized(&self, size: WindowSize) -> Result<(), HandlerError> {
            if let Ok(mut h) = self.handler.try_borrow_mut() {
                h.resized(size);
            }
            Ok(())
        }
        fn on_event(&self, event: Event) -> EventStatus {
            if self.phase.get() == 2 && matches!(event, Event::Window(WindowEvent::RedrawRequested))
            {
                self.exposed.set(true);
            }
            self.handler.borrow_mut().on_event_inner(&event)
        }
    }
    let initial = if large { (1200, 1100) } else { (240, 200) };
    let resized = if large { (1150, 1050) } else { (200, 160) };
    for _ in 0..2 {
        let (send, recv) = channel();
        let shared = Arc::new(Mutex::new(Shared {
            ui: Ui::default(),
            view: Green { size: initial },
        }));
        let window = Window::create(
            settings("MORF CPU regression", initial)
                .with_resizable(false)
                .with_scale_factor_override(Some(1.0)),
            move |cx| {
                let requests = Arc::new(Requests::default());
                let mut handler = Handler::new(shared, requests, initial, 1.0);
                handler.software_only = !resize_failure
                    && (handler.software_only
                        || std::env::var("WGPU_BACKEND").as_deref() != Ok("metal"));
                handler.x11_window = match cx.window_handle()?.as_raw() {
                    raw_window_handle::RawWindowHandle::Xlib(h) => h.window as u32,
                    raw_window_handle::RawWindowHandle::Xcb(h) => h.window.get(),
                    _ => unreachable!(),
                };
                handler
                    .requests
                    .x11_window
                    .store(handler.x11_window, Ordering::Release);
                Ok(Probe {
                    handler: RefCell::new(handler),
                    cx,
                    phase: std::cell::Cell::new(0),
                    traced: std::cell::Cell::new(255),
                    exposed: std::cell::Cell::new(false),
                    resize_failure,
                    initial,
                    resized,
                    recovered_size: std::cell::Cell::new(initial),
                    result: RefCell::new(Some(send)),
                })
            },
        )
        .expect("CPU window");
        window.show().unwrap();
        let result = recv.recv_timeout(Duration::from_secs(30));
        window.close();
        result
            .expect("CPU frame callback")
            .expect("CPU presentation");
    }
}

/// A knob that claims Escape.
struct Knob {
    value: f64,
}

impl View for Knob {
    fn build(&mut self, ui: &mut Ui, _: &Input) -> El {
        knob(ui, "k", "K", &mut self.value, 0.0..=1.0).into()
    }
    fn changed(&mut self) -> bool {
        false
    }
    fn request_resize(&mut self, _: u32, _: u32) -> bool {
        false
    }
    fn claims_key(&self, key: &Key, _: Mods) -> bool {
        *key == Key::Escape
    }
}

fn handler(size: (u32, u32), scale: f64) -> Handler<Knob> {
    let shared = Arc::new(Mutex::new(Shared {
        ui: Ui::default(),
        view: Knob { value: 0.5 },
    }));
    Handler::new(shared, Arc::default(), size, scale)
}

#[test]
fn an_error_logger_cannot_unwind_out_of_the_native_callback_guard() {
    struct PanickingLogger;
    impl View for PanickingLogger {
        fn build(&mut self, _: &mut Ui, _: &Input) -> El {
            morf::prelude::block(64., 64.)
        }
        fn changed(&mut self) -> bool {
            false
        }
        fn request_resize(&mut self, _: u32, _: u32) -> bool {
            false
        }
        fn log(&mut self, _: &str) {
            panic!("logger failed too");
        }
    }
    let shared = Arc::new(Mutex::new(Shared {
        ui: Ui::default(),
        view: PanickingLogger,
    }));
    let mut handler = Handler::new(shared, Arc::default(), (64, 64), 1.0);
    assert_eq!(
        guard(&mut handler, |_| panic!("window callback failed")),
        None::<()>
    );
}

#[test]
fn native_close_signal_is_model_free_and_fires_once_before_drop() {
    let model = Arc::new(Mutex::new(()));
    let called = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hook: CloseHook = {
        let model = Arc::clone(&model);
        let called = Arc::clone(&called);
        Arc::new(move || {
            assert!(
                model.try_lock().is_err(),
                "fixture must retain the model borrow"
            );
            called.fetch_add(1, Ordering::Relaxed);
        })
    };
    let _borrow = model.lock().unwrap();
    let signal = NativeClose {
        hook: Some(Arc::clone(&hook)),
        fired: Cell::new(false),
    };
    signal.fire();
    signal.fire();
    drop(signal);
    assert_eq!(called.load(Ordering::Relaxed), 1);
    drop(NativeClose {
        hook: Some(hook),
        fired: Cell::new(false),
    });
    assert_eq!(called.load(Ordering::Relaxed), 2);
}

#[cfg(target_os = "linux")]
#[test]
fn dialog_parent_is_cleared_on_close_and_old_handler_drop_preserves_reopen() {
    let mut old = handler((240, 200), 1.0);
    assert_eq!(old.requests.x11_window(), None);
    old.x11_window = 42;
    old.requests.x11_window.store(42, Ordering::Release);
    assert_eq!(old.requests.x11_window(), Some(42));
    old.on_event_inner(&Event::Window(WindowEvent::WillClose));
    assert_eq!(old.requests.x11_window(), None);
    let requests = Arc::clone(&old.requests);
    requests.x11_window.store(43, Ordering::Release);
    drop(old);
    assert_eq!(requests.x11_window(), Some(43));
    let mut current = handler((240, 200), 1.0);
    current.requests = Arc::clone(&requests);
    current.x11_window = 43;
    drop(current);
    assert_eq!(requests.x11_window(), None);
}

/// Run with an X11 display and compute-capable EGL driver:
/// `WGPU_BACKEND=gl cargo test -p morf-baseview native_surface_presents_and_reopens -- --ignored`
#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a live X11 display and graphics driver"]
fn native_surface_presents_and_reopens() {
    use morf::prelude::Paints;
    use std::sync::mpsc::{Sender, channel};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt, ImageFormat};

    struct Green;
    impl View for Green {
        fn build(&mut self, _: &mut Ui, _: &Input) -> El {
            morf::prelude::block(240., 200.).fill(morf::prelude::Color::srgb(0., 1., 0.))
        }
        fn changed(&mut self) -> bool {
            false
        }
        fn request_resize(&mut self, _: u32, _: u32) -> bool {
            false
        }
    }

    struct Probe {
        // Drop graphics before the native context, as the production handler does.
        gpu: RefCell<Option<Host>>,
        cx: WindowContext,
        result: RefCell<Option<Sender<Result<(), String>>>>,
    }
    impl WindowHandler for Probe {
        fn on_frame(&self) -> Result<(), HandlerError> {
            if let Some(send) = self.result.borrow_mut().take() {
                let started = Instant::now();
                eprintln!("native_surface stage=callback");
                let result = (|| {
                    let mut gpu = open_gpu(&self.cx, (240, 200))?;
                    eprintln!(
                        "native_surface stage=opened elapsed_ms={:.3}",
                        started.elapsed().as_secs_f64() * 1000.,
                    );
                    let shared = Arc::new(Mutex::new(Shared {
                        ui: Ui::default(),
                        view: Green,
                    }));
                    let mut h = Handler::new(shared, Arc::default(), (240, 200), 1.0);
                    h.step();
                    let scene = lock(&h.shared).ui.scene_snapshot().ok_or("no scene")?;
                    for replacement in 0..3 {
                        eprintln!(
                            "native_surface stage=replace_begin replacement={replacement} elapsed_ms={:.3}",
                            started.elapsed().as_secs_f64() * 1000.,
                        );
                        if replacement != 0 {
                            let (surface, _) = surface::create(
                                gpu.instance(),
                                self.cx.platform_handle(),
                                (240, 200),
                            )?;
                            gpu.try_replace_surface(surface)
                                .map_err(|e| format!("replacement {replacement}: {e}"))?;
                            assert_eq!(gpu.generation(), replacement);
                        }
                        if !matches!(
                            gpu.present(&scene, Affine::IDENTITY)
                                .map_err(|e| e.to_string())?,
                            Frame::Presented(_)
                        ) {
                            return Err(format!(
                                "frame after replacement {replacement} was not presented"
                            ));
                        }
                        eprintln!(
                            "native_surface stage=presented replacement={replacement} elapsed_ms={:.3}",
                            started.elapsed().as_secs_f64() * 1000.,
                        );
                    }
                    // Check actual presented pixels, including the bottom edge.
                    // An oversized GL swapchain previously shifted this image
                    // upward and left a black strip although present succeeded.
                    let window = match self.cx.window_handle().map_err(|e| e.to_string())?.as_raw()
                    {
                        raw_window_handle::RawWindowHandle::Xlib(h) => {
                            u32::try_from(h.window).map_err(|e| e.to_string())?
                        }
                        raw_window_handle::RawWindowHandle::Xcb(h) => h.window.get(),
                        _ => return Err("expected X11 native fixture".into()),
                    };
                    let (connection, _) = x11rb::rust_connection::RustConnection::connect(None)
                        .map_err(|e| e.to_string())?;
                    let visual_id = connection
                        .get_window_attributes(window)
                        .map_err(|e| e.to_string())?
                        .reply()
                        .map_err(|e| e.to_string())?
                        .visual;
                    let geometry = connection
                        .get_geometry(window)
                        .map_err(|e| e.to_string())?
                        .reply()
                        .map_err(|e| e.to_string())?;
                    if (geometry.width, geometry.height) != (240, 200) {
                        return Err(
                            "native pixel fixture must use its configured physical extent".into(),
                        );
                    }
                    let visual = connection
                        .setup()
                        .roots
                        .iter()
                        .flat_map(|s| &s.allowed_depths)
                        .flat_map(|d| &d.visuals)
                        .find(|v| v.visual_id == visual_id)
                        .ok_or("missing native visual")?;
                    let deadline = Instant::now() + Duration::from_secs(1);
                    loop {
                        let pixels = [20, 180]
                            .into_iter()
                            .map(|y| {
                                connection
                                    .get_image(ImageFormat::Z_PIXMAP, window, 20, y, 1, 1, u32::MAX)
                                    .map_err(|e| e.to_string())?
                                    .reply()
                                    .map_err(|e| e.to_string())
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        if pixels.iter().all(|p| {
                            let Some(format) = connection
                                .setup()
                                .pixmap_formats
                                .iter()
                                .find(|f| f.depth == p.depth)
                            else {
                                return false;
                            };
                            let count = usize::from(format.bits_per_pixel / 8);
                            if count == 0 || count > 4 || p.data.len() < count {
                                return false;
                            }
                            let mut bytes = [0; 4];
                            let pixel = if connection.setup().image_byte_order
                                == x11rb::protocol::xproto::ImageOrder::LSB_FIRST
                            {
                                bytes[..count].copy_from_slice(&p.data[..count]);
                                u32::from_le_bytes(bytes)
                            } else {
                                bytes[4 - count..].copy_from_slice(&p.data[..count]);
                                u32::from_be_bytes(bytes)
                            };
                            visual.green_mask != 0
                                && f64::from(pixel & visual.green_mask)
                                    / f64::from(visual.green_mask)
                                    > 0.78
                                && pixel & (visual.red_mask | visual.blue_mask) == 0
                        }) {
                            break;
                        }
                        if Instant::now() >= deadline {
                            return Err(format!(
                                "native surface lost top/bottom pixels: {:?}",
                                pixels.iter().map(|p| &p.data).collect::<Vec<_>>(),
                            ));
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    *self.gpu.borrow_mut() = Some(gpu);
                    Ok(())
                })();
                eprintln!(
                    "native_surface stage=complete elapsed_ms={:.3} result={result:?}",
                    started.elapsed().as_secs_f64() * 1000.,
                );
                let _ = send.send(result);
            }
            Ok(())
        }
        fn resized(&self, _: WindowSize) -> Result<(), HandlerError> {
            Ok(())
        }
        fn on_event(&self, _: Event) -> EventStatus {
            EventStatus::Ignored
        }
    }

    for (parented, map_first) in [(false, false), (true, true), (true, false)] {
        for round in 0..2 {
            eprintln!("native_surface parented={parented} map_first={map_first} round={round}");
            let parent = parented.then(|| {
                let (send, recv) = channel();
                let window = Window::create(
                    settings("MORF regression parent", (240, 200))
                        .with_resizable(false)
                        .with_scale_factor_override(Some(1.0)),
                    move |cx| {
                        send.send(cx.platform_handle()).expect("parent handle");
                        Ok(Probe {
                            gpu: RefCell::new(None),
                            cx,
                            result: RefCell::new(None),
                        })
                    },
                )
                .expect("parent creation");
                let handle = recv
                    .recv_timeout(Duration::from_secs(30))
                    .expect("parent handle");
                if map_first {
                    window.show().expect("parent mapping before attachment");
                }
                (window, handle)
            });
            let mut options = settings("MORF presentation regression", (240, 200))
                .with_resizable(false)
                .with_scale_factor_override(Some(1.0));
            if let Some((_, handle)) = &parent {
                options = options.with_parent(handle);
            }
            let (send, recv) = channel();
            let window = Window::create(options, |cx| {
                Ok(Probe {
                    gpu: RefCell::new(None),
                    cx,
                    result: RefCell::new(Some(send)),
                })
            })
            .expect("native window creation");
            window.show().expect("native window mapping");
            if let Some((window, _)) = &parent
                && !map_first
            {
                window.show().expect("parent mapping after attachment");
            }
            // This callback initializes three complete renderers, including cold
            // checked-shader JIT. Bound that work separately from frame pacing;
            // the CI child deadline still rejects a stalled driver.
            let result = recv.recv_timeout(Duration::from_secs(120));
            window.close();
            result
                .expect("first frame callback")
                .expect("native presentation");
        }
    }
}

fn key(key: HostKey, code: Code, state: KeyState, modifiers: Modifiers) -> Event {
    Event::Keyboard(KeyboardEvent {
        state,
        key,
        code,
        modifiers,
        ..KeyboardEvent::default()
    })
}

#[test]
fn baseview_events_reach_the_driver_in_its_terms() {
    let mut h = handler((640, 400), 1.0);
    h.resized(WindowSize::from_logical(
        LogicalSize::new(320.0, 200.0),
        2.0,
    ));
    assert_eq!((h.driver.size(), h.driver.ui_scale()), ((640, 400), 2.0));
    h.on_event_inner(&Event::Mouse(MouseEvent::CursorMoved {
        // baseview's pointer is in pixels.
        position: PhysicalPosition::new(20.0, 40.0),
        modifiers: Modifiers::default(),
    }));
    assert_eq!(h.driver.pointer().pos, Some(Point::new(10.0, 20.0)));
    // X11 samples a press's state before the modifier is set...
    let alt = |state, m| key(HostKey::Named(NamedKey::Alt), Code::AltLeft, state, m);
    h.on_event_inner(&alt(KeyState::Down, Modifiers::default()));
    assert!(h.driver.pointer().mods.alt);
    // ...and a release's while it is still held.
    h.on_event_inner(&alt(KeyState::Up, Modifiers::ALT));
    assert!(!h.driver.pointer().mods.alt);

    h.step();
    let space = key(
        HostKey::Character(" ".into()),
        Code::Space,
        KeyState::Down,
        Modifiers::default(),
    );
    assert_eq!(h.on_event_inner(&space), EventStatus::Ignored);
    let escape = key(
        HostKey::Named(NamedKey::Escape),
        Code::Escape,
        KeyState::Down,
        Modifiers::default(),
    );
    assert_eq!(h.on_event_inner(&escape), EventStatus::Captured);
    lock(&h.shared).ui.focus("k");
    let up = key(
        HostKey::Named(NamedKey::ArrowUp),
        Code::ArrowUp,
        KeyState::Down,
        Modifiers::default(),
    );
    assert_eq!(h.on_event_inner(&up), EventStatus::Captured);
}

#[test]
fn a_redraw_request_from_the_host_thread_is_a_frame() {
    let mut h = handler((400, 300), 1.0);
    assert!(h.step(), "the first tick paints");
    for _ in 0..600 {
        h.step();
    }
    assert!(!h.step(), "a settled window paints nothing");
    h.requests.redraw();
    assert!(h.step());
}

#[test]
fn focus_request_wakes_the_native_thread_and_coalesces_until_taken() {
    let requests = Requests::default();
    let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&wakes);
    requests.bind_requester(Some(baseview::FrameRequester::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
    })));
    requests.focus();
    requests.focus();
    assert_eq!(wakes.load(Ordering::Relaxed), 2);
    assert!(requests.focus.swap(false, Ordering::AcqRel));
    assert!(!requests.focus.swap(false, Ordering::AcqRel));
}

#[test]
fn native_shortcut_filter_reserves_space_without_running_the_worker_hook() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut h = handler((400, 300), 1.0);
    let heard = Arc::new(AtomicUsize::new(0));
    let log = Arc::clone(&heard);
    h.requests.on_key_filtered(
        Arc::new(|event| event.key == NativeKey::Text(" ".into())),
        Arc::new(Mutex::new(move |_: &Ui, _: &KeyEvent| {
            log.fetch_add(1, Ordering::Relaxed);
            true
        })),
    );
    let space = key(
        HostKey::Character(" ".into()),
        Code::Space,
        KeyState::Down,
        Modifiers::default(),
    );
    let other = key(
        HostKey::Character("a".into()),
        Code::KeyA,
        KeyState::Down,
        Modifiers::default(),
    );
    let Event::Keyboard(space_key) = &space else {
        unreachable!()
    };
    let Event::Keyboard(other_key) = &other else {
        unreachable!()
    };
    assert!(h.requests.claims_key(&key_event(space_key)));
    assert!(!h.requests.claims_key(&key_event(other_key)));
    assert_eq!(heard.load(Ordering::Relaxed), 0);
    h.step();
    assert_eq!(h.on_event_inner(&other), EventStatus::Ignored);
    assert_eq!(heard.load(Ordering::Relaxed), 0);
    assert_eq!(h.on_event_inner(&space), EventStatus::Captured);
    assert_eq!(heard.load(Ordering::Relaxed), 1);
}

#[test]
fn a_pre_text_selection_survives_translated_characters() {
    let mut h = handler((400, 300), 1.0);
    let heard = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&heard);
    let hook: KeyHook = Arc::new(Mutex::new(move |_: &Ui, event: &KeyEvent| {
        log.lock().unwrap().push((event.key.clone(), event.down));
        true
    }));
    h.requests.on_key_filtered(
        Arc::new(|event| event.key == NativeKey::Text("a".into())),
        Arc::clone(&hook),
    );
    h.step();
    let Event::Keyboard(base) = key(
        HostKey::Character("a".into()),
        Code::KeyA,
        KeyState::Down,
        Modifiers::CAPS_LOCK,
    ) else {
        unreachable!()
    };
    h.on_event_inner(&Event::KeyboardCapture {
        key: base.clone(),
        captured: true,
    });
    for state in [KeyState::Down, KeyState::Up] {
        assert_eq!(
            h.on_event_inner(&key(
                HostKey::Character("A".into()),
                Code::KeyA,
                state,
                Modifiers::CAPS_LOCK
            )),
            EventStatus::Captured
        );
    }
    assert_eq!(
        *heard.lock().unwrap(),
        [
            (NativeKey::Text("A".into()), true),
            (NativeKey::Text("A".into()), false),
        ]
    );
    h.requests.on_key_filtered(
        Arc::new(|event| event.key == NativeKey::Text("A".into())),
        hook,
    );
    h.on_event_inner(&Event::KeyboardCapture {
        key: base,
        captured: false,
    });
    for state in [KeyState::Down, KeyState::Up] {
        h.on_event_inner(&key(
            HostKey::Character("A".into()),
            Code::KeyA,
            state,
            Modifiers::CAPS_LOCK,
        ));
    }
    assert_eq!(
        heard.lock().unwrap().len(),
        2,
        "declined base keys must not enter the hook after translation"
    );
}

#[test]
fn a_filtered_hook_keeps_the_press_route_after_modifiers_change() {
    let mut h = handler((400, 300), 1.0);
    let heard = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&heard);
    h.requests.on_key_filtered(
        Arc::new(|event| event.mods.ctrl),
        Arc::new(Mutex::new(move |_: &Ui, event: &KeyEvent| {
            log.lock().unwrap().push((event.key.clone(), event.down));
            true
        })),
    );
    h.step();
    let a = |state, modifiers| key(HostKey::Character("a".into()), Code::KeyA, state, modifiers);
    for (state, modifiers) in [
        (KeyState::Down, Modifiers::CONTROL),
        (KeyState::Down, Modifiers::empty()),
        (KeyState::Up, Modifiers::empty()),
    ] {
        assert_eq!(
            h.on_event_inner(&a(state, modifiers)),
            EventStatus::Captured
        );
    }
    assert_eq!(
        *heard.lock().unwrap(),
        [
            (NativeKey::Text("a".into()), true),
            (NativeKey::Text("a".into()), true),
            (NativeKey::Text("a".into()), false),
        ]
    );
    // A press rejected before Ctrl is held must not enter the hook mid-press.
    for (state, modifiers) in [
        (KeyState::Down, Modifiers::empty()),
        (KeyState::Down, Modifiers::CONTROL),
        (KeyState::Up, Modifiers::CONTROL),
    ] {
        h.on_event_inner(&a(state, modifiers));
    }
    assert_eq!(heard.lock().unwrap().len(), 3);
    // Losing native focus discards ownership before the next physical press.
    h.on_event_inner(&a(KeyState::Down, Modifiers::empty()));
    h.on_event_inner(&Event::Window(WindowEvent::Unfocused));
    h.on_event_inner(&a(KeyState::Down, Modifiers::CONTROL));
    h.on_event_inner(&a(KeyState::Up, Modifiers::empty()));
    assert_eq!(heard.lock().unwrap().len(), 5);
}

#[test]
fn a_key_hook_hears_downs_and_ups_first_and_can_take_them() {
    let mut h = handler((400, 300), 1.0);
    let heard = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&heard);
    h.requests
        .on_key(Arc::new(Mutex::new(move |_: &Ui, e: &KeyEvent| {
            log.lock().unwrap().push((e.key.clone(), e.down));
            // Takes "a" only.
            e.key == NativeKey::Text("a".into())
        })));
    h.step();
    let a = |state| {
        key(
            HostKey::Character("a".into()),
            Code::KeyA,
            state,
            Modifiers::default(),
        )
    };
    assert_eq!(h.on_event_inner(&a(KeyState::Down)), EventStatus::Captured);
    assert_eq!(h.on_event_inner(&a(KeyState::Up)), EventStatus::Captured);
    // Not taken: MORF routes it as before, and the knob claims Escape.
    let escape = key(
        HostKey::Named(NamedKey::Escape),
        Code::Escape,
        KeyState::Down,
        Modifiers::default(),
    );
    assert_eq!(h.on_event_inner(&escape), EventStatus::Captured);
    let space = key(
        HostKey::Character(" ".into()),
        Code::Space,
        KeyState::Down,
        Modifiers::default(),
    );
    assert_eq!(h.on_event_inner(&space), EventStatus::Ignored);
    assert_eq!(
        *heard.lock().unwrap(),
        [
            (NativeKey::Text("a".into()), true),
            (NativeKey::Text("a".into()), false),
            (NativeKey::Named(Key::Escape), true),
            (NativeKey::Text(" ".into()), true),
        ]
    );
}

#[test]
fn keys_the_ui_leaves_reach_the_unhandled_key_hook_only() {
    let mut h = handler((400, 300), 1.0);
    let offered = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&offered);
    h.requests
        .on_unhandled_key(Arc::new(move |e: &KeyboardEvent| {
            log.lock().unwrap().push(e.code);
            // Takes Space only, as the standalone's transport would.
            e.code == Code::Space
        }));
    h.step();
    let press = |k, code| key(k, code, KeyState::Down, Modifiers::default());
    let space = press(HostKey::Character(" ".into()), Code::Space);
    assert_eq!(h.on_event_inner(&space), EventStatus::Captured);
    let z = press(HostKey::Character("z".into()), Code::KeyZ);
    assert_eq!(h.on_event_inner(&z), EventStatus::Ignored);
    // The knob claims Escape, so the hook never hears it.
    let escape = press(HostKey::Named(NamedKey::Escape), Code::Escape);
    assert_eq!(h.on_event_inner(&escape), EventStatus::Captured);
    assert_eq!(*offered.lock().unwrap(), [Code::Space, Code::KeyZ]);
}

#[test]
fn ime_configuration_converts_geometry_and_keeps_native_text_ranges() {
    let source = morf::host::ImeConfiguration {
        id: "field".into(),
        area: (Point::new(10.0, 20.0), morf::scene::Size::new(1.0, 16.0)),
        text: "a😀é".into(),
        selection: 1..5,
        marked: Some(1..5),
    };
    let a = native_ime(source.clone(), 1.5);
    assert_eq!(a.position, PhysicalPosition::new(15.0, 30.0));
    assert_eq!(a.size, baseview::dpi::PhysicalSize::new(1.5, 24.0));
    assert_eq!((a.selection.clone(), a.marked.clone()), (1..5, Some(1..5)));
    assert_eq!(a, native_ime(source.clone(), 1.5));
    assert_ne!(
        a,
        native_ime(source, 2.0),
        "DPI changes update candidate placement"
    );
}

#[test]
fn native_composition_reaches_the_driver_once() {
    struct InputSpy {
        seen: Vec<morf::prelude::Ime>,
        text: String,
    }
    impl View for InputSpy {
        fn build(&mut self, _: &mut Ui, input: &Input) -> El {
            self.seen.extend(input.ime.clone());
            self.text.push_str(&input.text);
            morf::prelude::block(20.0, 20.0)
        }
        fn changed(&mut self) -> bool {
            false
        }
        fn request_resize(&mut self, _: u32, _: u32) -> bool {
            false
        }
    }
    let shared = Arc::new(Mutex::new(Shared {
        ui: Ui::default(),
        view: InputSpy {
            seen: Vec::new(),
            text: String::new(),
        },
    }));
    let mut h = Handler::new(Arc::clone(&shared), Arc::default(), (200, 100), 1.0);
    h.step();
    for event in [
        baseview::Ime::Enabled,
        baseview::Ime::Selection(1..5),
        baseview::Ime::Preedit {
            text: "日本".into(),
            cursor: Some((6, 6)),
        },
        baseview::Ime::Commit("日本".into()),
        baseview::Ime::Disabled,
    ] {
        assert_eq!(h.on_event_inner(&Event::Ime(event)), EventStatus::Captured);
    }
    h.step();
    let s = lock(&shared);
    assert_eq!(s.view.seen.len(), 5);
    assert!(matches!(&s.view.seen[3], morf::prelude::Ime::Commit(s) if s == "日本"));
    assert!(
        s.view.text.is_empty(),
        "composition has its own channel, never duplicated as typed text"
    );
}

#[test]
fn scene_snapshot_does_not_hold_the_model_lock() {
    let mut h = handler((640, 400), 1.0);
    h.step();
    let snapshot = lock(&h.shared).ui.scene_snapshot().unwrap();
    let mut model = h.shared.try_lock().expect("native callback can reenter");
    assert!(Arc::ptr_eq(&snapshot, &model.ui.scene_snapshot().unwrap()));
    model.ui.blur();
    assert!(snapshot.surface("k").is_some());
}

#[test]
fn queued_native_callbacks_can_reenter_and_preserve_event_order() {
    let queue = RefCell::new(VecDeque::from([1, 2]));
    let mut delivered = Vec::new();
    drain_events(&queue, |event| {
        delivered.push(event);
        if event == 1 {
            queue.borrow_mut().push_back(3);
        }
    });
    assert_eq!(delivered, [1, 2, 3]);
    assert!(queue.borrow().is_empty());
}

/// Hosts may delete the drawable before asking the editor to close. The native
/// thread must terminate and release its handler without another frame/resize.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires an isolated X11 display"]
fn native_destroyed_parent_and_drawable_stop_callbacks() {
    use raw_window_handle::{HandleError, HasWindowHandle, WindowHandle, XcbWindowHandle};
    use std::num::NonZeroU32;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::{Sender, channel};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt, CreateWindowAux, WindowClass};

    struct Parent(NonZeroU32);
    impl HasWindowHandle for Parent {
        #[expect(
            unsafe_code,
            reason = "the fixture owns the native parent during child creation"
        )]
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            // SAFETY: the fixture owns this parent throughout child creation.
            Ok(unsafe { WindowHandle::borrow_raw(XcbWindowHandle::new(self.0).into()) })
        }
    }
    struct Probe {
        callbacks: Arc<AtomicUsize>,
        closes: Arc<AtomicUsize>,
        first_frame: RefCell<Option<Sender<()>>>,
        dropped: Sender<()>,
    }
    impl WindowHandler for Probe {
        fn on_frame(&self) -> Result<(), HandlerError> {
            self.callbacks.fetch_add(1, Ordering::SeqCst);
            if let Some(send) = self.first_frame.borrow_mut().take() {
                let _ = send.send(());
            }
            Ok(())
        }
        fn resized(&self, _: WindowSize) -> Result<(), HandlerError> {
            self.callbacks.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn on_event(&self, event: Event) -> EventStatus {
            if matches!(event, Event::Window(WindowEvent::WillClose)) {
                self.closes.fetch_add(1, Ordering::SeqCst);
            }
            EventStatus::Ignored
        }
    }
    impl Drop for Probe {
        fn drop(&mut self) {
            let _ = self.dropped.send(());
        }
    }

    let (conn, screen) = x11rb::rust_connection::RustConnection::connect(None).unwrap();
    for parented in [true, false] {
        let parent = conn.generate_id().unwrap();
        conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            parent,
            conn.setup().roots[screen].root,
            0,
            0,
            64,
            64,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )
        .unwrap()
        .check()
        .unwrap();
        conn.map_window(parent).unwrap().check().unwrap();
        let parent_handle = Parent(NonZeroU32::new(parent).unwrap());
        let settings = settings("MORF destroyed drawable regression", (64, 64));
        let settings = if parented {
            settings.with_parent(&parent_handle)
        } else {
            settings
        };
        let callbacks = Arc::new(AtomicUsize::new(0));
        let closes = Arc::new(AtomicUsize::new(0));
        let (first_send, first_recv) = channel();
        let (drop_send, drop_recv) = channel();
        let (id_send, id_recv) = channel();
        let counter = Arc::clone(&callbacks);
        let close_counter = Arc::clone(&closes);
        let child = Window::create(settings, move |cx| {
            let id = match cx.window_handle()?.as_raw() {
                raw_window_handle::RawWindowHandle::Xlib(h) => h.window as u32,
                raw_window_handle::RawWindowHandle::Xcb(h) => h.window.get(),
                _ => unreachable!(),
            };
            id_send.send(id).unwrap();
            Ok(Probe {
                callbacks: counter,
                closes: close_counter,
                first_frame: RefCell::new(Some(first_send)),
                dropped: drop_send,
            })
        })
        .unwrap();
        let child_id = id_recv.recv_timeout(Duration::from_secs(3)).unwrap();
        child.show().unwrap();
        first_recv
            .recv_timeout(Duration::from_secs(3))
            .expect("live native frame");
        conn.destroy_window(if parented { parent } else { child_id })
            .unwrap()
            .check()
            .unwrap();
        assert!(
            conn.get_window_attributes(child_id)
                .unwrap()
                .reply()
                .is_err(),
            "server must delete the drawable"
        );
        // No explicit child.close(): destruction itself must stop and drop it.
        drop_recv
            .recv_timeout(Duration::from_secs(3))
            .expect("destroyed drawable must release its native handler");
        assert_eq!(closes.load(Ordering::SeqCst), 1);
        let finished = callbacks.load(Ordering::SeqCst);
        child.close();
        assert_eq!(callbacks.load(Ordering::SeqCst), finished);
        assert_eq!(closes.load(Ordering::SeqCst), 1);
        if !parented {
            conn.destroy_window(parent).unwrap().check().unwrap();
        }
    }
}

#[test]
fn live_poll_interval_is_set_and_cleared_without_a_wake() {
    let requests = Requests::default();
    assert_eq!(requests.poll_interval(), None);
    requests.set_poll_interval(Some(Duration::from_millis(16)));
    assert_eq!(requests.poll_interval(), Some(Duration::from_millis(16)));
    requests.set_poll_interval(Some(Duration::ZERO));
    assert_eq!(requests.poll_interval(), Some(Duration::from_micros(1)));
    requests.set_poll_interval(None);
    assert_eq!(requests.poll_interval(), None);
}

#[test]
fn settled_adapter_schedules_no_periodic_timer_while_deadlines_and_redraw_wake_promptly() {
    let now = Instant::now();
    // Settled window (GPU ready or permanent CPU, no animation, no redraw, no poll_interval): Idle.
    assert_eq!(
        adapter_frame_demand(now, None, None, false, false, false, false, now, false),
        baseview::FrameDemand::Idle
    );
    assert_eq!(
        adapter_frame_demand(now, None, None, false, false, false, true, now, false),
        baseview::FrameDemand::Idle
    );
    // External redraw wakes immediately.
    assert_eq!(
        adapter_frame_demand(now, None, None, false, true, false, false, now, false),
        baseview::FrameDemand::At(now)
    );
    // Exact animation/tooltip/caret deadline fires on time.
    let deadline = now + Duration::from_millis(400);
    assert_eq!(
        adapter_frame_demand(
            now,
            Some(deadline),
            None,
            false,
            false,
            false,
            false,
            now,
            false
        ),
        baseview::FrameDemand::At(deadline)
    );
    // Active GPU init polls at 25 ms; GPU retry backoff schedules exact deadline.
    assert_eq!(
        adapter_frame_demand(now, None, None, false, false, false, true, now, true),
        baseview::FrameDemand::At(now + Duration::from_millis(25))
    );
    let backoff = now + Duration::from_secs(2);
    assert_eq!(
        adapter_frame_demand(now, None, None, false, false, false, true, backoff, false),
        baseview::FrameDemand::At(backoff)
    );
}

#[test]
fn queued_motion_coalesces_only_adjacent_equal_modifier_samples_and_preserves_barriers() {
    let mut queue = VecDeque::new();
    let movement = |x, modifiers| {
        Event::Mouse(MouseEvent::CursorMoved {
            position: PhysicalPosition::new(x, 1.),
            modifiers,
        })
    };
    let none = Modifiers::default();
    for x in 0..1000 {
        enqueue_event(&mut queue, movement(f64::from(x), none), false);
    }
    let key_event = key(
        HostKey::Character("a".into()),
        Code::KeyA,
        KeyState::Down,
        none,
    );
    enqueue_event(&mut queue, key_event, false);
    enqueue_event(&mut queue, movement(1001., none), false);
    enqueue_event(
        &mut queue,
        Event::Ime(baseview::Ime::Commit("😀".into())),
        false,
    );
    enqueue_event(&mut queue, movement(1002., none), false);
    enqueue_event(&mut queue, movement(1003., Modifiers::SHIFT), false);
    enqueue_event(
        &mut queue,
        Event::Mouse(MouseEvent::ButtonReleased {
            button: MouseButton::Left,
            modifiers: Modifiers::SHIFT,
        }),
        false,
    );
    assert_eq!(queue.len(), 7);
    assert!(
        matches!(queue.pop_front(), Some(Event::Mouse(MouseEvent::CursorMoved {
        position, ..
    })) if position.x == 999.)
    );
    assert!(matches!(queue.pop_front(), Some(Event::Keyboard(_))));
    assert!(
        matches!(queue.pop_front(), Some(Event::Mouse(MouseEvent::CursorMoved {
        position, ..
    })) if position.x == 1001.)
    );
    assert!(
        matches!(queue.pop_front(), Some(Event::Ime(baseview::Ime::Commit(text))) if text == "😀")
    );
    assert!(
        matches!(queue.pop_front(), Some(Event::Mouse(MouseEvent::CursorMoved {
        position, ..
    })) if position.x == 1002.)
    );
    assert!(
        matches!(queue.pop_front(), Some(Event::Mouse(MouseEvent::CursorMoved {
        position, modifiers
    })) if position.x == 1003. && modifiers == Modifiers::SHIFT)
    );
    assert!(matches!(
        queue.pop_front(),
        Some(Event::Mouse(MouseEvent::ButtonReleased { .. }))
    ));
}

#[derive(Default)]
struct Stroke(Vec<Point>);
impl View for Stroke {
    fn build(&mut self, _: &mut Ui, input: &Input) -> El {
        if input.pointer.buttons.contains(Button::Primary) {
            self.0.extend_from_slice(&input.trail);
            self.0.extend(input.pointer.pos);
        }
        morf::prelude::block(100., 100.)
    }
    fn changed(&mut self) -> bool {
        false
    }
    fn request_resize(&mut self, _: u32, _: u32) -> bool {
        false
    }
}

#[test]
fn queued_drag_samples_reach_the_driver_trail_across_drains() {
    let shared = Arc::new(Mutex::new(Shared {
        ui: Ui::default(),
        view: Stroke::default(),
    }));
    let mut h = Handler::new(shared.clone(), Arc::default(), (200, 200), 2.0);
    h.step();
    // The press was delivered directly in an earlier native callback; it is
    // absent from the busy-handler inbox throughout both subsequent drains.
    let buttons = NativeButtons::default();
    let press = Event::Mouse(MouseEvent::ButtonPressed {
        button: MouseButton::Left,
        modifiers: Modifiers::empty(),
    });
    buttons.observe(&press);
    h.on_event_inner(&press);
    h.step();
    lock(&shared).view.0.clear();
    let queue = RefCell::new(VecDeque::new());
    let bends = [
        [
            Point::new(10., 10.),
            Point::new(20., 35.),
            Point::new(35., 20.),
        ],
        [
            Point::new(45., 40.),
            Point::new(60., 15.),
            Point::new(75., 30.),
        ],
    ];
    for segment in bends {
        for p in segment {
            enqueue_event(
                &mut queue.borrow_mut(),
                Event::Mouse(MouseEvent::CursorMoved {
                    position: PhysicalPosition::new(p.x * 2., p.y * 2.),
                    modifiers: Modifiers::empty(),
                }),
                buttons.held(),
            );
        }
        drain_events(&queue, |event| {
            h.on_event_inner(&event);
        });
        h.step();
        assert!(queue.borrow().is_empty());
    }
    assert_eq!(lock(&shared).view.0, bends.concat());
}

#[test]
fn native_button_tracking_keeps_other_buttons_and_resets_on_focus_loss_or_close() {
    let buttons = NativeButtons::default();
    let edge = |button, down| {
        Event::Mouse(if down {
            MouseEvent::ButtonPressed {
                button,
                modifiers: Modifiers::empty(),
            }
        } else {
            MouseEvent::ButtonReleased {
                button,
                modifiers: Modifiers::empty(),
            }
        })
    };
    buttons.observe(&edge(MouseButton::Left, true));
    buttons.observe(&edge(MouseButton::Other(255), true));
    buttons.observe(&edge(MouseButton::Left, false));
    assert!(buttons.held(), "releasing one button must retain the other");
    buttons.observe(&edge(MouseButton::Other(255), false));
    assert!(!buttons.held());
    for reset in [WindowEvent::Unfocused, WindowEvent::WillClose] {
        buttons.observe(&edge(MouseButton::Right, true));
        buttons.observe(&edge(MouseButton::Right, true));
        buttons.observe(&Event::Window(reset));
        assert!(!buttons.held());
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires an isolated X11 display"]
fn native_reentrant_drag_keeps_the_driver_trail_after_a_direct_press() {
    use std::sync::mpsc::{Sender, channel};

    struct Probe {
        adapter: native_worker::NativeAdapter,
        shared: Arc<Mutex<Shared<Stroke>>>,
        queued: Cell<bool>,
        result: RefCell<Option<Sender<Result<(), String>>>>,
    }
    impl WindowHandler for Probe {
        fn frame_demand(&self) -> baseview::FrameDemand {
            self.adapter.frame_demand()
        }
        fn on_frame(&self) -> Result<(), HandlerError> {
            self.adapter.on_frame()?;
            let bends = [
                Point::new(10., 10.),
                Point::new(20., 35.),
                Point::new(35., 20.),
                Point::new(45., 40.),
                Point::new(60., 15.),
                Point::new(75., 30.),
            ];
            let Ok(shared) = self.shared.try_lock() else {
                return Ok(());
            };
            if !self.queued.replace(true) {
                // Deliver native input while the model is borrowed. The new
                // adapter queues it rather than borrowing a synchronous Handler.
                self.adapter
                    .on_event(Event::Mouse(MouseEvent::ButtonPressed {
                        button: MouseButton::Left,
                        modifiers: Modifiers::empty(),
                    }));
                for p in bends {
                    self.adapter.on_event(Event::Mouse(MouseEvent::CursorMoved {
                        position: PhysicalPosition::new(p.x, p.y),
                        modifiers: Modifiers::empty(),
                    }));
                }
                return Ok(());
            }
            // The worker can complete after this callback. Its completion wake
            // drives another callback even if the scene has no pixel damage.
            if shared.view.0.len() >= bends.len()
                && let Some(send) = self.result.borrow_mut().take()
            {
                let received = &shared.view.0;
                let result = if received.as_slice() == bends.as_slice() {
                    Ok(())
                } else {
                    Err(format!("native stroke lost bends: {received:?}"))
                };
                let _ = send.send(result);
            }
            Ok(())
        }
        fn on_event(&self, event: Event) -> EventStatus {
            self.adapter.on_event(event)
        }
        fn resized(&self, size: WindowSize) -> Result<(), HandlerError> {
            self.adapter.resized(size)
        }
    }
    let shared = Arc::new(Mutex::new(Shared {
        ui: Ui::default(),
        view: Stroke::default(),
    }));
    let (send, receive) = channel();
    let window = Window::create(
        settings("MORF reentrant stroke regression", (200, 200))
            .with_scale_factor_override(Some(1.0)),
        move |cx| {
            Ok(Probe {
                adapter: build(shared.clone(), Arc::default(), false)(cx)?,
                shared,
                queued: Cell::new(false),
                result: RefCell::new(Some(send)),
            })
        },
    )
    .expect("native window creation");
    window.show().expect("native window mapping");
    let result = receive.recv_timeout(Duration::from_secs(30));
    window.close();
    result
        .expect("native frame callback")
        .expect("complete stroke");
}

#[test]
fn native_idle_wake_from_worker_does_not_invalidate_or_paint() -> Result<(), String> {
    let mut h = handler((400, 300), 1.0);
    for _ in 0..600 {
        h.step();
    }
    assert!(!h.step(), "settled editor paints no frames");
    let opening = std::thread::current().id();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let called = Arc::clone(&calls);
    let shared = Arc::clone(&h.shared);
    h.requests.on_idle(Arc::new(move || {
        assert!(
            shared.try_lock().is_ok(),
            "native idle runs outside the model lock"
        );
        called
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(std::thread::current().id());
    }));
    let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&wakes);
    h.requests
        .bind_requester(Some(baseview::FrameRequester::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        })));
    let requests = Arc::clone(&h.requests);
    let producer = std::thread::spawn(move || {
        requests.request_native_idle();
        assert!(!requests.redraw.load(Ordering::Acquire));
        std::thread::current().id()
    })
    .join()
    .map_err(|_| "producer panicked")?;
    assert_ne!(producer, opening);
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    assert!(
        calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    );
    assert!(!h.step(), "host work does not repaint the editor");
    assert_eq!(
        *calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        [opening]
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires an isolated X11 display"]
fn native_policies_keep_ui_on_worker_and_x11_lifecycle_on_native_thread() {
    use std::sync::mpsc::channel;

    let shared = Arc::new(Mutex::new(Shared {
        ui: Ui::default(),
        view: Knob { value: 0.5 },
    }));
    for _ in 0..2 {
        let requests = Arc::new(Requests::default());
        let (native_send, native_receive) = channel();
        let (pointer_send, pointer_receive) = channel();
        let (x11_send, x11_receive) = channel();
        requests.on_native_start(move || {
            native_send.send(std::thread::current().id()).unwrap();
        });
        let mut pointer_send = Some(pointer_send);
        requests.on_pointer(Arc::new(Mutex::new(move |_: &Ui| {
            if let Some(send) = pointer_send.take() {
                send.send(std::thread::current().id()).unwrap();
            }
            false
        })));
        requests.on_x11_window(Arc::new(Mutex::new(move |id| {
            x11_send.send((id, std::thread::current().id())).unwrap();
        })));
        let model_guard = lock(&shared);
        let window = open_floating_threaded(
            "MORF native policy lifecycle",
            (100, 100),
            None,
            Arc::clone(&shared),
            Arc::clone(&requests),
        )
        .expect("native policy window creation");
        let native_thread = native_receive
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        let (id, creation_thread) = x11_receive.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(creation_thread, native_thread);
        assert_eq!(requests.x11_window(), id);
        assert!(id.is_some());
        drop(model_guard);
        let worker_thread = pointer_receive
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        assert_ne!(
            worker_thread, native_thread,
            "pointer policy needs the worker Ui"
        );
        let model_guard = lock(&shared);
        std::thread::spawn(move || window.close()).join().unwrap();
        let (id, cancellation_thread) = x11_receive.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(id, None);
        assert_eq!(cancellation_thread, native_thread);
        assert_eq!(requests.x11_window(), None);
        drop(model_guard);
        assert!(
            x11_receive.try_recv().is_err(),
            "cancellation must be delivered once"
        );
    }
}

#[test]
fn an_os_rescale_tells_the_view_its_logical_size_once() {
    struct Rescales(Vec<(f64, (u32, u32))>);
    impl View for Rescales {
        fn build(&mut self, _: &mut Ui, _: &Input) -> El {
            morf::prelude::block(64., 64.)
        }
        fn changed(&mut self) -> bool {
            false
        }
        fn request_resize(&mut self, _: u32, _: u32) -> bool {
            false
        }
        fn rescaled(&mut self, scale: f64, logical: (u32, u32)) {
            self.0.push((scale, logical));
        }
    }
    let shared = Arc::new(Mutex::new(Shared {
        ui: Ui::default(),
        view: Rescales(Vec::new()),
    }));
    let mut handler = Handler::new(Arc::clone(&shared), Arc::default(), (200, 100), 1.0);
    let size = |scale| WindowSize::from_logical(baseview::dpi::LogicalSize::new(200., 100.), scale);
    // A host's resize at the same scale, or a pinned scale, is not a rescale.
    handler.resized(size(1.0));
    handler.on_event_inner(&Event::Window(WindowEvent::ScaleFactorChanged(1.0)));
    handler.resized(size(1.0));
    handler.on_event_inner(&Event::Window(WindowEvent::ScaleFactorChanged(1.5)));
    handler.resized(size(1.5));
    handler.resized(size(1.5));
    assert_eq!(lock(&shared).view.0, [(1.5, (200, 100))]);
}

#[test]
fn direct_handler_applies_wheel_policy_for_lines_fling_and_pixel_passthrough() {
    use morf::prelude::Vec2;

    #[derive(Default)]
    struct WheelRecorder(Vec<Vec2>);
    impl View for WheelRecorder {
        fn build(&mut self, _: &mut Ui, input: &Input) -> El {
            if input.wheel != Vec2::ZERO {
                self.0.push(input.wheel);
            }
            morf::prelude::block(200., 200.)
        }
        fn changed(&mut self) -> bool {
            false
        }
        fn request_resize(&mut self, _: u32, _: u32) -> bool {
            false
        }
    }

    let make_handler = |policy: Option<WheelPolicy>| {
        let shared = Arc::new(Mutex::new(Shared {
            ui: Ui::default(),
            view: WheelRecorder::default(),
        }));
        let requests = Arc::new(Requests::default());
        if let Some(policy) = policy {
            requests.set_wheel_policy(policy);
        }
        let mut h = Handler::new(Arc::clone(&shared), requests, (200, 200), 1.0);
        assert!(h.step(), "initial layout frame");
        let line = lock(&shared).ui.theme().text;
        (h, shared, line)
    };

    let wheel_lines = |x: f32, y: f32| {
        Event::Mouse(MouseEvent::WheelScrolled {
            delta: ScrollDelta::Lines { x, y },
            modifiers: Modifiers::empty(),
        })
    };
    let wheel_pixels = |x: f32, y: f32| {
        Event::Mouse(MouseEvent::WheelScrolled {
            delta: ScrollDelta::Pixels { x, y },
            modifiers: Modifiers::empty(),
        })
    };

    // The default policy scrolls one notch NOTCH_LINES text rows, exactly once.
    let notch = morf::host::NOTCH_LINES;
    let (mut default_h, default_shared, line) = make_handler(None);
    default_h.on_event_inner(&wheel_lines(0.0, 1.0));
    default_h.on_event_inner(&wheel_pixels(2.5, -7.5));
    assert!(default_h.step());
    assert_eq!(
        lock(&default_shared).view.0,
        [Vec2::new(0.0, -(notch * line)), Vec2::new(2.5, 7.5)]
    );

    // Linear NOTCH_LINES policy scales line notches and leaves pixels exact.
    let linear_policy =
        WheelPolicy::new(notch as f32, WheelAcceleration::Disabled).expect("valid linear policy");
    let (mut linear_h, linear_shared, line) = make_handler(Some(linear_policy));
    linear_h.on_event_inner(&wheel_lines(0.0, 1.0));
    linear_h.on_event_inner(&wheel_lines(0.0, 1.0));
    linear_h.on_event_inner(&wheel_pixels(1.5, -4.0));
    assert!(linear_h.step());
    assert_eq!(
        lock(&linear_shared).view.0,
        [
            Vec2::new(0.0, -(notch * line)),
            Vec2::new(0.0, -(notch * line)),
            Vec2::new(1.5, 4.0),
        ]
    );

    // Fling policy accelerates rapid same-direction notches, resets on reversal,
    // and passes pixel deltas through untouched.
    let fling_policy =
        WheelPolicy::new(notch as f32, WheelAcceleration::Fling).expect("valid fling policy");
    // Event times are supplied, so scheduler pauses cannot reset the run.
    let (mut fling_h, fling_shared, line) = make_handler(Some(fling_policy));
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    fling_h.on_event_at(&wheel_lines(0.0, 1.0), at(0));
    fling_h.on_event_at(&wheel_lines(0.0, 1.0), at(10));
    fling_h.on_event_at(&wheel_lines(0.0, 1.0), at(20));
    fling_h.on_event_at(&wheel_lines(0.0, -1.0), at(30));
    fling_h.on_event_at(&wheel_pixels(-3.0, 6.0), at(40));
    // A pause of 90 ms or more ends the run.
    fling_h.on_event_at(&wheel_lines(0.0, -1.0), at(50));
    fling_h.on_event_at(&wheel_lines(0.0, -1.0), at(140));
    assert!(fling_h.step());
    assert_eq!(
        lock(&fling_shared).view.0,
        [
            Vec2::new(0.0, -(notch * 1.0 * line)),
            Vec2::new(0.0, -(notch * 1.25 * line)),
            Vec2::new(0.0, -(notch * 1.5 * line)),
            Vec2::new(0.0, notch * 1.0 * line),
            Vec2::new(-3.0, -6.0),
            Vec2::new(0.0, notch * 1.25 * line),
            Vec2::new(0.0, notch * 1.0 * line),
        ]
    );
}
