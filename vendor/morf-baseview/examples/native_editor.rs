//! Native parent/child editor smoke test. Set MORF_EXPECT_SOFTWARE=1 when
//! deliberately selecting an unavailable WGPU_BACKEND to test CPU fallback.

use baseview::{
    Event, EventStatus, HandlerError, Window, WindowContext, WindowEvent, WindowHandler,
    WindowSettings, WindowSize, dpi::LogicalSize,
};
use morf::host::{Shared, View};
use morf::prelude::*;
use morf_baseview::Requests;
use std::cell::{Cell, RefCell};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[cfg(feature = "test-support")]
#[path = "native_editor/input.rs"]
mod input;

const INITIAL: (u32, u32) = (240, 200);
const RESIZED: (u32, u32) = (320, 240);
type Outcome = Arc<Mutex<Option<Result<(), String>>>>;

/// How long a round may wait for the background GPU handover (or, when CPU is
/// expected, for the automatic fallback to be concluded and logged).
const HANDOVER: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Green {
    #[cfg(feature = "test-support")]
    input: input::Probe,
    gpu_unavailable_logged: bool,
}

impl View for Green {
    fn build(&mut self, ui: &mut Ui, _: &Input) -> El {
        #[cfg(feature = "test-support")]
        if input::enabled() {
            return self.input.build(ui);
        }
        let _ = ui;
        block(320., 240.).fill(Color::srgb(0., 1., 0.))
    }

    fn after_frame(&mut self, ui: &mut Ui) {
        #[cfg(feature = "test-support")]
        if input::enabled() {
            self.input.clicks += usize::from(ui.get("row").clicked);
        }
        let _ = ui;
    }

    fn changed(&mut self) -> bool {
        false
    }

    fn request_resize(&mut self, _: u32, _: u32) -> bool {
        false
    }

    fn log(&mut self, line: &str) {
        self.gpu_unavailable_logged |= line.contains("GPU unavailable");
        eprintln!("{line}");
    }
}

enum Phase {
    Open,
    Frame,
    Resized,
}

struct State {
    // The child is closed before its model or the parent's native context drops.
    child: Option<Window>,
    shared: Arc<Mutex<Shared<Green>>>,
    requests: Arc<Requests>,
    closes: Arc<AtomicUsize>,
    phase: Phase,
    round: usize,
    first_frame: u64,
    opened: Instant,
    #[cfg(feature = "test-support")]
    input: input::Script,
}

struct Parent {
    state: RefCell<State>,
    cx: WindowContext,
    outcome: Outcome,
    busy: Cell<bool>,
    started: Instant,
    software: bool,
}

impl Parent {
    fn advance(&self) -> Result<bool, String> {
        if self.started.elapsed() > Duration::from_secs(35) {
            return Err("native editor phases did not finish within 35 seconds".into());
        }
        let mut state = self.state.borrow_mut();
        match state.phase {
            Phase::Open => {
                if state.closes.load(Ordering::Acquire) != state.round {
                    return Err("previous editor did not signal exactly one close".into());
                }
                state.requests = Arc::new(Requests::default());
                let closes = Arc::clone(&state.closes);
                state.requests.on_close(Arc::new(move || {
                    closes.fetch_add(1, Ordering::AcqRel);
                }));
                eprintln!("native_editor: round {} opening child", state.round + 1);
                state.child = Some(
                    morf_baseview::open(
                        &self.cx,
                        "MORF native editor smoke",
                        INITIAL,
                        Some(1.0),
                        Arc::clone(&state.shared),
                        Arc::clone(&state.requests),
                    )
                    .ok_or("MORF child creation failed")?,
                );
                #[cfg(feature = "test-support")]
                {
                    state.input = input::Script::default();
                }
                state.opened = Instant::now();
                state.phase = Phase::Frame;
            }
            Phase::Frame | Phase::Resized => {
                let child = state.child.as_ref().ok_or("missing child")?;
                if !child.is_open() {
                    return Err("native child is not open during its presentation checks".into());
                }
                if state.closes.load(Ordering::Acquire) != state.round {
                    return Err("child closed before its presentation checks completed".into());
                }
                let Some(presented) = state.requests.presentation() else {
                    return Ok(false);
                };
                // CPU-first startup: the first frame is software either way.
                // Wait, bounded, for the expected outcome; any other CPU
                // reason (fallback after the GPU was up) fails at once.
                let automatic = std::env::var("MORF_RENDERER").as_deref() != Ok("cpu");
                let startup = presented.software && presented.reason == "CPU startup";
                let fallback_logged = state
                    .shared
                    .lock()
                    .map_err(|e| e.to_string())?
                    .view
                    .gpu_unavailable_logged;
                // Expecting CPU: an automatic fallback must be decided and logged.
                // Expecting GPU: wait unless the editor already gave up on it.
                let waiting = if self.software {
                    automatic && !fallback_logged
                } else {
                    startup && !fallback_logged
                };
                if waiting {
                    if state.opened.elapsed() > HANDOVER {
                        return Err(format!(
                            "no GPU handover (software={}) within {HANDOVER:?}: {presented:?}",
                            self.software
                        ));
                    }
                    return Ok(false);
                }
                if presented.software != self.software {
                    return Err(format!(
                        "expected software={}, observed {presented:?}",
                        self.software
                    ));
                }
                let resized = matches!(state.phase, Phase::Resized);
                let wanted = if resized { RESIZED } else { INITIAL };
                if presented.size != wanted || presented.frames <= state.first_frame {
                    return Ok(false);
                }
                let native = child.size();
                if (native.physical.width, native.physical.height) != wanted {
                    return Ok(false);
                }
                if state
                    .shared
                    .lock()
                    .map_err(|e| e.to_string())?
                    .ui
                    .scene()
                    .is_none()
                {
                    return Err("presentation did not have a resolved MORF scene".into());
                }
                eprintln!(
                    "native_editor: round {} {} presented {presented:?}",
                    state.round + 1,
                    if resized { "resized" } else { "initial" }
                );
                if resized {
                    #[cfg(feature = "test-support")]
                    if input::enabled() && !input::advance(&mut state)? {
                        return Ok(false);
                    }
                    eprintln!("native_editor: round {} closing child", state.round + 1);
                    state.child.take().ok_or("missing child at close")?.close();
                    state.round += 1;
                    if state.closes.load(Ordering::Acquire) != state.round {
                        return Err("child close hook did not fire exactly once".into());
                    }
                    state.first_frame = 0;
                    state.phase = Phase::Open;
                    return Ok(state.round == 2);
                }
                state.first_frame = presented.frames;
                self.cx
                    .resize(LogicalSize::new(420., 340.))
                    .map_err(|e| e.to_string())?;
                state.requests.resize(RESIZED.0, RESIZED.1);
                state.requests.redraw();
                state.phase = Phase::Resized;
            }
        }
        Ok(false)
    }

    fn finish(&self, result: Result<(), String>) {
        // Keep the first verdict: a later callback must not mask the cause.
        self.outcome.lock().unwrap().get_or_insert(result);
        let child = self.state.borrow_mut().child.take();
        if let Some(child) = child {
            child.close();
        }
        self.cx.request_close();
    }
}

impl WindowHandler for Parent {
    fn on_frame(&self) -> Result<(), HandlerError> {
        // Opening, resizing and closing can synchronously re-enter native callbacks.
        if self.busy.replace(true) {
            return Ok(());
        }
        let result = self.advance();
        match result {
            Ok(true) => self.finish(Ok(())),
            Err(error) => self.finish(Err(error)),
            Ok(false) => {}
        }
        self.busy.set(false);
        Ok(())
    }

    fn resized(&self, _: WindowSize) -> Result<(), HandlerError> {
        Ok(())
    }

    fn on_event(&self, event: Event) -> EventStatus {
        if matches!(event, Event::Window(WindowEvent::WillClose)) {
            // Never borrow the model or block a re-entrant callback on a state borrow.
            let child = self
                .state
                .try_borrow_mut()
                .ok()
                .and_then(|mut state| state.child.take());
            if let Some(child) = child {
                child.close();
            }
        }
        EventStatus::Ignored
    }
}

fn run() -> Result<(), String> {
    let software = std::env::var("MORF_EXPECT_SOFTWARE").as_deref() == Ok("1");
    eprintln!("native_editor: expected software={software}");
    // SAFETY: this executable owns the process and uses only this baseview instance.
    #[expect(unsafe_code, reason = "standalone native smoke executable")]
    unsafe {
        baseview::assume_standalone_in_process();
    }
    let outcome: Outcome = Arc::new(Mutex::new(None));
    let result = Arc::clone(&outcome);
    let parent = Window::create(
        WindowSettings::new()
            .with_title("MORF native editor smoke parent")
            .with_size(LogicalSize::new(400., 300.))
            .with_scale_factor_override(Some(1.0)),
        move |cx| {
            Ok(Parent {
                state: RefCell::new(State {
                    child: None,
                    shared: Arc::new(Mutex::new(Shared {
                        ui: Ui::default()
                            .font(Font::new(epaint_default_fonts::HACK_REGULAR).unwrap()),
                        view: Green::default(),
                    })),
                    requests: Arc::new(Requests::default()),
                    closes: Arc::new(AtomicUsize::new(0)),
                    phase: Phase::Open,
                    round: 0,
                    first_frame: 0,
                    opened: Instant::now(),
                    #[cfg(feature = "test-support")]
                    input: input::Script::default(),
                }),
                cx,
                outcome: result,
                busy: Cell::new(false),
                started: Instant::now(),
                software,
            })
        },
    )
    .map_err(|e| e.to_string())?;
    // macOS and Windows pump their native event loops on this executable's main thread.
    parent.run_until_closed().map_err(|e| e.to_string())?;
    outcome
        .lock()
        .unwrap()
        .take()
        .unwrap_or_else(|| Err("parent closed before both editor rounds completed".into()))
}

fn main() -> ExitCode {
    // Covers a native call that stalls before the callback deadline can run.
    // This thread never touches native handles or the UI model and is joined on normal exit.
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let signal = Arc::clone(&done);
    let watchdog = std::thread::spawn(move || {
        let (lock, wake) = &*signal;
        let (finished, _) = wake
            .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(45), |done| !*done)
            .unwrap();
        if !*finished {
            eprintln!("native_editor: FAIL: native event loop or teardown stalled for 45 seconds");
            std::process::exit(1);
        }
    });
    let result = run();
    *done.0.lock().unwrap() = true;
    done.1.notify_one();
    watchdog.join().unwrap();
    match result {
        Ok(()) => {
            eprintln!("native_editor: PASS: child presented, resized, closed and reopened twice");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("native_editor: FAIL: {error}");
            ExitCode::FAILURE
        }
    }
}
