//! The bounded hop to the main thread, and the activation that uses it, with a main
//! thread that is first busy and then runs its run loop. The program's own `main` is that
//! thread, so the tests run without libtest's harness, in order, from a worker.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    reason = "a test program with its own `main`: a step that fails ends it, and it prints \
              its result; what it uses depends on the target"
)]

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn main() {
    apple::run();
}

#[cfg(not(any(target_os = "macos", target_os = "ios")))]
fn main() {
    println!("Audio Units are tested on Apple systems only");
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod apple {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use nova_au_common::editor::close_with_unit;
    use nova_au_common::elements::Buses;
    use nova_au_common::engine::{
        Activation, ActivationError, Announce, Engine, HostProxy, Kernel, UnitHost,
        activate_from_host, deactivate_from_host,
    };
    use nova_au_common::main_thread::{MainHop, is_main_thread, run_on_main_within};
    use nova_au_common::testing::main_bound::{self, Calls};
    use nova_plugin_api::{GuiSize, LoadedFormat, ParamRescanFlags, PluginError, PluginResult};
    use parking_lot::ReentrantMutex;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source: u8) -> i32;
    }

    /// What the main thread does next, told by the worker.
    enum Main {
        /// Stay off the run loop for this long, as a main thread blocked in a host does.
        Block(Duration),
        /// Run the run loop until told otherwise.
        Pump,
        Done,
    }

    pub(super) fn run() {
        assert!(is_main_thread());
        let (to_main, orders) = mpsc::channel();
        let worker = std::thread::spawn(move || tests(&to_main));
        let mut pumping = false;
        loop {
            match orders.try_recv() {
                Ok(Main::Block(time)) => {
                    pumping = false;
                    std::thread::sleep(time);
                }
                Ok(Main::Pump) => pumping = true,
                Ok(Main::Done) | Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if pumping {
                // SAFETY: the main thread's own run loop, in its default mode, for a
                // moment; the main dispatch queue is served from it.
                unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.01, 0) };
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        worker.join().expect("the tests");
        println!("main_hop: ok");
    }

    fn tests(main: &mpsc::Sender<Main>) {
        // The main thread is off its run loop until it is told to pump.
        work_the_main_thread_never_takes_up_is_never_run(main);
        an_editor_the_main_thread_does_not_close_is_closed_by_the_caller();
        an_activation_while_the_main_thread_is_blocked_fails_in_bounded_time(main);
        main.send(Main::Pump).unwrap();
        work_runs_on_a_main_thread_that_is_pumping();
        an_editor_is_closed_on_the_main_thread_and_never_twice_when_that_panics();
        a_plugin_that_needs_the_main_thread_is_activated_and_deactivated_there();
        a_plugin_activated_on_the_main_thread_is_deactivated_there_from_a_worker();
        a_plugin_that_does_not_say_so_stays_on_the_calling_thread();
        main.send(Main::Done).unwrap();
    }

    fn work_the_main_thread_never_takes_up_is_never_run(main: &mpsc::Sender<Main>) {
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let started = Instant::now();
        let answer = run_on_main_within(Duration::from_millis(50), move || {
            flag.store(true, Ordering::Release);
        });
        assert_eq!(answer, MainHop::NotTakenUp, "the caller gave up");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "in bounded time"
        );
        // The main thread comes back and serves its queue: the abandoned work is dropped.
        main.send(Main::Pump).unwrap();
        let reached = run_on_main_within(Duration::from_secs(5), || 7);
        assert_eq!(reached, MainHop::Ran(7), "the queue is served again");
        assert!(!ran.load(Ordering::Acquire), "work given up on never runs");
        main.send(Main::Block(Duration::ZERO)).unwrap();
        // Let the main thread leave its run loop before the next test relies on it.
        std::thread::sleep(Duration::from_millis(100));
    }

    fn work_runs_on_a_main_thread_that_is_pumping() {
        assert!(!is_main_thread());
        let on_main = run_on_main_within(Duration::from_secs(5), is_main_thread);
        assert_eq!(on_main, MainHop::Ran(true));
        // Work that started is waited for, past the limit.
        let slow = run_on_main_within(Duration::from_millis(20), || {
            std::thread::sleep(Duration::from_millis(200));
            1
        });
        assert_eq!(slow, MainHop::Ran(1));
        // A panic in the work wakes the caller, which hears that it started.
        let panicked = run_on_main_within(Duration::from_secs(5), || -> u8 { panic!("work") });
        assert_eq!(panicked, MainHop::Panicked);
    }

    /// Where an editor's close ran: on the main thread, and elsewhere.
    #[derive(Default)]
    struct Closes {
        on_main: AtomicU32,
        elsewhere: AtomicU32,
        panics: AtomicBool,
    }

    fn close_now(closes: &Closes) {
        let count = if is_main_thread() {
            &closes.on_main
        } else {
            &closes.elsewhere
        };
        count.fetch_add(1, Ordering::Relaxed);
        assert!(!closes.panics.load(Ordering::Relaxed), "the close");
    }

    fn an_editor_the_main_thread_does_not_close_is_closed_by_the_caller() {
        let closes = Arc::new(Closes::default());
        let started = Instant::now();
        let outcome = close_with_unit("test", &closes, close_now);
        assert_eq!(outcome, MainHop::NotTakenUp);
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "it gave up"
        );
        assert_eq!(count(&closes.on_main), 0);
        assert_eq!(count(&closes.elsewhere), 1);
    }

    fn an_editor_is_closed_on_the_main_thread_and_never_twice_when_that_panics() {
        let closes = Arc::new(Closes::default());
        assert_eq!(
            close_with_unit("test", &closes, close_now),
            MainHop::Ran(())
        );
        assert_eq!(count(&closes.on_main), 1);

        closes.panics.store(true, Ordering::Relaxed);
        assert_eq!(
            close_with_unit("test", &closes, close_now),
            MainHop::Panicked
        );
        assert_eq!(
            count(&closes.on_main),
            2,
            "it ran once more, on the main thread"
        );
        assert_eq!(count(&closes.elsewhere), 0, "and was not tried again here");
    }

    /// A front end with a host lock and nothing else of its own.
    struct TestUnit {
        engine: Engine<()>,
        buses: Buses,
        host: ReentrantMutex<RefCell<()>>,
    }

    // SAFETY: the buses hold CoreFoundation strings (the ports' names), immutable objects
    // with atomic retain counts, and the tests only read them.
    unsafe impl Send for TestUnit {}
    // SAFETY: as above.
    unsafe impl Sync for TestUnit {}

    impl Announce for TestUnit {
        fn latency_changed(&self) {}
    }

    impl UnitHost for TestUnit {
        type Render = ();

        fn engine(&self) -> &Engine<()> {
            &self.engine
        }

        fn activate(self: &Arc<Self>) -> Result<(), ActivationError> {
            self.engine.activate(
                &Activation {
                    sample_rate: 48_000.0,
                    min_frames: 1,
                    max_frames: 64,
                    offline: false,
                    double: false,
                },
                || Kernel::new(&self.engine, &self.buses, 64, 48_000.0, false),
                self.as_ref(),
            )
        }

        fn with_host_lock_if_free<T>(&self, call: impl FnOnce() -> T) -> Option<T> {
            let _host = self.host.try_lock()?;
            Some(call())
        }

        fn params_rescanned(self: &Arc<Self>, _flags: ParamRescanFlags) {}

        fn preset_loaded(&self, _load_key: &str) {}

        fn resize_requested(self: &Arc<Self>, _size: GuiSize) -> PluginResult<()> {
            Err(PluginError::InvalidState)
        }

        fn track_name(&self) -> Option<String> {
            None
        }
    }

    /// A unit over a plugin that activates only on the main thread; `declares` is whether
    /// it says so.
    fn unit(declares: bool) -> (Arc<TestUnit>, Arc<Calls>) {
        let (entry, calls, description) = main_bound::entry(declares);
        let proxy = Arc::new(HostProxy::<TestUnit>::new());
        let created = Engine::create(
            "test",
            entry,
            0,
            &description,
            LoadedFormat::Auv2,
            &proxy,
            (),
        )
        .expect("the plugin");
        let buses = Buses::new(&created.engine.sources);
        let unit = Arc::new(TestUnit {
            engine: created.engine,
            buses,
            host: ReentrantMutex::new(RefCell::new(())),
        });
        proxy.bind(Arc::downgrade(&unit));
        (unit, calls)
    }

    fn count(counter: &std::sync::atomic::AtomicU32) -> u32 {
        counter.load(Ordering::Relaxed)
    }

    fn an_activation_while_the_main_thread_is_blocked_fails_in_bounded_time(
        main: &mpsc::Sender<Main>,
    ) {
        main.send(Main::Block(Duration::from_secs(2))).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let (unit, calls) = unit(true);
        let started = Instant::now();
        let mut host = unit.host.lock();
        assert!(!activate_from_host(&unit, &mut host));
        drop(host);
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "it gave up"
        );
        assert_eq!(count(&calls.refused_off_main), 0, "never tried here");
        // Once the main thread is back, the abandoned attempt doesn't run behind the
        // caller's back.
        std::thread::sleep(Duration::from_secs(2));
        main.send(Main::Pump).unwrap();
        assert_eq!(
            run_on_main_within(Duration::from_secs(5), || ()),
            MainHop::Ran(())
        );
        assert_eq!(count(&calls.activated_on_main), 0);
        unit.engine.teardown();
        main.send(Main::Block(Duration::ZERO)).unwrap();
        std::thread::sleep(Duration::from_millis(100));
    }

    fn a_plugin_that_needs_the_main_thread_is_activated_and_deactivated_there() {
        let (unit, calls) = unit(true);
        let mut host = unit.host.lock();
        // The caller holds its host lock, as a selector does: the hop must not wait on it.
        assert!(activate_from_host(&unit, &mut host));
        assert_eq!(count(&calls.refused_off_main), 0, "not tried here first");
        assert_eq!(count(&calls.activated_on_main), 1);
        assert!(unit.engine.lock_proc().rendering);

        deactivate_from_host(&unit, &mut host);
        assert_eq!(count(&calls.deactivated_on_main), 1);
        assert_eq!(count(&calls.deactivated_off_main), 0);
        assert!(!unit.engine.lock_proc().rendering);

        // A caller that holds the lock twice can't release it: the main thread doesn't
        // wait for it, and the activation fails instead of hanging.
        let outer = unit.host.lock();
        assert!(!activate_from_host(&unit, &mut host));
        drop(outer);
        drop(host);
        unit.engine.teardown();
    }

    /// A host may initialize a unit on its main thread and uninitialize it on a worker.
    fn a_plugin_activated_on_the_main_thread_is_deactivated_there_from_a_worker() {
        let (unit, calls) = unit(true);
        let on_main = unit.clone();
        let activated = run_on_main_within(Duration::from_secs(5), move || {
            let mut host = on_main.host.lock();
            activate_from_host(&on_main, &mut host)
        });
        assert_eq!(activated, MainHop::Ran(true));
        assert_eq!(count(&calls.activated_on_main), 1);

        let mut host = unit.host.lock();
        deactivate_from_host(&unit, &mut host);
        assert_eq!(count(&calls.deactivated_on_main), 1);
        assert_eq!(count(&calls.deactivated_off_main), 0);
        drop(host);
        unit.engine.teardown();
    }

    fn a_plugin_that_does_not_say_so_stays_on_the_calling_thread() {
        let (unit, calls) = unit(false);
        let mut host = unit.host.lock();
        assert!(!activate_from_host(&unit, &mut host));
        assert_eq!(count(&calls.refused_off_main), 1, "its refusal is final");
        assert_eq!(count(&calls.activated_on_main), 0);
        drop(host);
        unit.engine.teardown();
    }
}
