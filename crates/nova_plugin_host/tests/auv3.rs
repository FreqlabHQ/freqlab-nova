//! Version 3 Audio Units through AudioToolbox's asynchronous instantiation and v2 bridge,
//! and through AVAudioUnit (for the AUAudioUnit's parameter tree, document state and user
//! presets): listing, instantiating (on the main thread, which runs its run loop while it
//! waits, and on another thread), parameters, processing, state, presets, MIDI and the
//! view controller.
//!
//! Uses whatever v3 unit the system has (an app extension, else macOS's own v3 speech
//! synthesizers); prints SKIP for that part when there is none. Apple's v2 effect and
//! instrument always run through the same asynchronous paths, so those are covered on
//! every Mac. Runs without libtest's harness so it is on the main thread, as AppKit and a
//! main-thread completion need.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    reason = "a test program with its own `main`: a step that fails panics, and each that \
              passes prints its name; what it uses depends on the target"
)]

#[cfg(target_os = "macos")]
fn main() {
    macos::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("Audio Units are tested on macOS only");
}

#[cfg(target_os = "macos")]
mod macos {
    use nova_graph::{Event, EventBuffer, EventKind};
    use nova_plugin_host::au::{
        AuComponentInfo, AuDescription, AuInstance, AuInstantiateOptions, v3_components,
    };
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSBackingStoreType, NSView, NSWindow, NSWindowStyleMask};
    use objc2_foundation::{NSDate, NSPoint, NSRect, NSRunLoop, NSSize};
    use raw_window_handle::{AppKitWindowHandle, RawWindowHandle};

    const BLOCK: usize = 256;

    fn pump(seconds: f64) {
        let until = NSDate::dateWithTimeIntervalSinceNow(seconds);
        NSRunLoop::currentRunLoop().runUntilDate(&until);
    }

    /// Whether `check` holds within two seconds, running the main run loop meanwhile.
    fn eventually(mut check: impl FnMut() -> bool) -> bool {
        for _ in 0..40 {
            if check() {
                return true;
            }
            pump(0.05);
        }
        check()
    }

    fn av() -> AuInstantiateOptions {
        AuInstantiateOptions {
            av_audio_unit: true,
            ..AuInstantiateOptions::default()
        }
    }

    pub(super) fn run() {
        let mtm = MainThreadMarker::new().expect("the test runs on the main thread");
        let _app = NSApplication::sharedApplication(mtm);
        // Far off any screen, never ordered front: nothing appears.
        let frame = NSRect::new(
            NSPoint::new(-30_000.0, -30_000.0),
            NSSize::new(900.0, 700.0),
        );
        // SAFETY: plain AppKit window creation on the main thread.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                frame,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: the window is owned by this `Retained`, which outlives every use of it.
        unsafe { window.setReleasedWhenClosed(false) };
        let view = window.contentView().expect("a content view");

        an_apple_effect_runs_through_asynchronous_instantiation();
        an_apple_instrument_plays_through_asynchronous_instantiation();
        avaudiounit_exposes_the_au_audio_unit_of_the_same_instance();
        instantiation_waits_off_the_main_thread_while_the_main_thread_runs();

        let units = v3_components();
        for unit in &units {
            println!(
                "v3 unit: {} {} (flags {:#x}, in-process: {})",
                unit.description.id(),
                unit.full_name,
                unit.flags,
                unit.can_load_in_process()
            );
        }
        // Every app extension's effect, instrument and MIDI processor (Nova's AUv3 builds,
        // when registered); macOS's speech synthesizers (`ausp`) otherwise.
        let preferred = [b"aufx", b"aumu", b"aumf", b"aumi", b"augn"];
        let chosen: Vec<&AuComponentInfo> = units
            .iter()
            .filter(|unit| preferred.contains(&&unit.description.kind.to_be_bytes()))
            .collect();
        let chosen = if chosen.is_empty() {
            units.first().into_iter().collect()
        } else {
            chosen
        };
        if chosen.is_empty() {
            println!("SKIP: no version 3 Audio Unit is installed");
        }
        for unit in chosen {
            a_v3_unit_is_hosted_through_the_bridge(unit, &view);
        }
        window.close();
    }

    /// Renders `blocks` blocks (with a note first when `note`); the last output, its peak,
    /// the render errors and the MIDI events the unit sent.
    fn render(
        instance: &mut AuInstance,
        blocks: usize,
        note: bool,
    ) -> (Vec<Vec<f32>>, f32, u32, usize) {
        let inputs: usize = instance
            .bus_channels(true)
            .iter()
            .map(|&c| c as usize)
            .sum();
        let outputs: usize = instance
            .bus_channels(false)
            .iter()
            .map(|&c| c as usize)
            .sum();
        let mut processor = instance
            .activate(48_000.0, BLOCK as u32)
            .expect("activates");
        let input: Vec<Vec<f32>> = (0..inputs)
            .map(|_| (0..BLOCK).map(|i| (i as f32 * 0.05).sin() * 0.5).collect())
            .collect();
        let mut output = vec![vec![0.0_f32; BLOCK]; outputs];
        let mut events_in = EventBuffer::default();
        let mut events_out = EventBuffer::default();
        let mut peak = 0.0_f32;
        let mut midi_out = 0;
        for block in 0..blocks {
            events_in.clear();
            if note && block == 0 {
                events_in.push(Event {
                    time: 0,
                    kind: EventKind::Midi {
                        port: 0,
                        data: [0x90, 60, 110],
                    },
                });
            }
            events_out.clear();
            processor.process_block(
                BLOCK,
                &input,
                &mut output,
                (&events_in, &mut events_out),
                None,
            );
            for sample in output.iter().flatten() {
                assert!(sample.is_finite(), "finite output");
                peak = peak.max(sample.abs());
            }
            midi_out += events_out
                .iter()
                .filter(|event| matches!(event.kind, EventKind::Midi { .. }))
                .count();
        }
        let errors = processor.render_errors();
        instance.deactivate(processor).unwrap();
        (output, peak, errors, midi_out)
    }

    fn an_apple_effect_runs_through_asynchronous_instantiation() {
        // AUMatrixReverb has factory presets; AUDelay is the fallback.
        let description = ["mrev", "dely"]
            .iter()
            .filter_map(|subtype| AuDescription::new("aufx", subtype, "appl"))
            .find(|description| AuInstance::instantiate(*description, Default::default()).is_ok())
            .expect("an Apple effect");
        let mut effect = AuInstance::instantiate(description, Default::default()).unwrap();
        assert!(!effect.info().is_v3());
        let params = effect.params();
        assert!(!params.is_empty(), "parameters through the instance");
        let param = params
            .iter()
            .find(|p| !p.is_read_only() && p.max > p.min)
            .expect("a writable parameter");
        let low = param.min as f32;
        let high = param.max as f32;
        effect.set_param(param.id, high).unwrap();
        assert_eq!(effect.param_value(param.id), Some(high));
        let (_, peak, errors, _) = render(&mut effect, 20, false);
        assert_eq!(errors, 0);
        assert!(peak > 0.0, "the effect passes signal: {peak}");
        let state = effect.save_state().unwrap();
        effect.set_param(param.id, low).unwrap();
        effect.load_state(&state).unwrap();
        assert_eq!(
            effect.param_value(param.id),
            Some(high),
            "ClassInfo restored {}",
            param.name
        );
        let presets = effect.factory_presets();
        if let Some((number, name)) = presets.first() {
            effect.load_factory_preset(*number).unwrap();
            assert_eq!(
                effect.current_preset().map(|(n, _)| n),
                Some(*number),
                "{name}"
            );
        }
        println!(
            "test an_apple_effect_runs_through_asynchronous_instantiation ({}, {} presets) ... ok",
            description.id(),
            presets.len()
        );
    }

    fn an_apple_instrument_plays_through_asynchronous_instantiation() {
        let description = AuDescription::new("aumu", "dls ", "appl").unwrap();
        let mut synth = AuInstance::instantiate(description, Default::default()).unwrap();
        let (_, peak, errors, _) = render(&mut synth, 16, true);
        assert_eq!(errors, 0);
        assert!(peak > 0.001, "the note sounds: {peak}");
        println!("test an_apple_instrument_plays_through_asynchronous_instantiation ... ok");
    }

    fn avaudiounit_exposes_the_au_audio_unit_of_the_same_instance() {
        let description = AuDescription::new("aufx", "dely", "appl").unwrap();
        let mut delay = AuInstance::instantiate(description, av()).unwrap();
        assert!(delay.au_audio_unit().is_some());
        let tree = delay.v3_params().unwrap();
        let params = delay.params();
        assert_eq!(tree.len(), params.len(), "{tree:?}");
        let param = params
            .iter()
            .find(|p| !p.is_read_only() && p.max > p.min)
            .unwrap();
        let address = u64::from(param.id);
        let entry = tree.iter().find(|p| p.address == address).unwrap();
        assert!(!entry.name.is_empty());
        let middle = ((param.min + param.max) / 2.0) as f32;
        delay.set_v3_param(address, middle).unwrap();
        assert!(
            (delay.param_value(param.id).unwrap() - middle).abs() < 1e-4,
            "the tree and the bridge are one unit"
        );
        assert!((delay.v3_param_value(address).unwrap() - middle).abs() < 1e-4);
        assert!(delay.set_v3_param(u64::MAX, 0.0).is_err());

        let document = delay.save_document_state().unwrap();
        delay.set_param(param.id, param.min as f32).unwrap();
        delay.load_document_state(&document).unwrap();
        assert!(
            (delay.param_value(param.id).unwrap() - middle).abs() < 1e-4,
            "document state restored"
        );
        assert!(delay.load_document_state(b"not a plist").is_err());

        let (_, peak, errors, _) = render(&mut delay, 20, false);
        assert_eq!(errors, 0);
        assert!(peak > 0.0);

        if delay.supports_user_presets() {
            user_presets_round_trip(&mut delay, param.id, address);
        } else {
            println!("note: AUDelay through AVAudioUnit keeps no user presets");
        }
        // A unit made without AVAudioUnit has no AUAudioUnit.
        let plain = AuInstance::instantiate(description, Default::default()).unwrap();
        assert!(plain.au_audio_unit().is_none());
        assert!(plain.v3_params().is_err());
        assert!(plain.user_presets().is_empty());
        println!("test avaudiounit_exposes_the_au_audio_unit_of_the_same_instance ... ok");
    }

    fn user_presets_round_trip(instance: &mut AuInstance, id: u32, address: u64) {
        let name = format!("nova-auv3-test-{}", std::process::id());
        instance.set_v3_param(address, 0.25).ok();
        let saved = instance.save_user_preset(&name).unwrap();
        assert!(saved < 0, "user presets are numbered below zero");
        // An out-of-process unit's list reaches the host through its XPC connection, a
        // moment after the save or delete returns.
        assert!(
            eventually(|| instance
                .user_presets()
                .iter()
                .any(|p| p.number == saved && p.name == name)),
            "the saved preset is listed"
        );
        let kept = instance.param_value(id);
        instance.set_v3_param(address, 0.75).ok();
        instance.load_user_preset(saved).unwrap();
        assert_eq!(instance.param_value(id), kept);
        instance.delete_user_preset(saved).unwrap();
        assert!(
            eventually(|| !instance.user_presets().iter().any(|p| p.name == name)),
            "the deleted preset is gone"
        );
        println!("user presets: saved, loaded and deleted {name}");
    }

    fn instantiation_waits_off_the_main_thread_while_the_main_thread_runs() {
        // A host creating units on a loader thread while its main thread keeps running.
        let worker = std::thread::spawn(|| {
            let description = AuDescription::new("aufx", "dely", "appl").unwrap();
            let delay = AuInstance::instantiate(description, Default::default());
            delay.map(|delay| delay.params().len())
        });
        while !worker.is_finished() {
            pump(0.01);
        }
        let params = worker.join().unwrap().unwrap();
        assert!(params > 0);
        println!("test instantiation_waits_off_the_main_thread_while_the_main_thread_runs ... ok");
    }

    fn a_v3_unit_is_hosted_through_the_bridge(unit: &AuComponentInfo, parent: &NSView) {
        let id = unit.description.id();
        // `new` takes the asynchronous path for v3 units by itself.
        let started = std::time::Instant::now();
        let mut instance = match AuInstance::new(unit.description) {
            Ok(instance) => instance,
            Err(error) => panic!("{id}: {error}"),
        };
        println!(
            "{id}: instantiated in {:?}, out of process: {:?}",
            started.elapsed(),
            instance.is_loaded_out_of_process()
        );
        assert!(instance.info().is_v3());

        let params = instance.params();
        println!("{id}: {} parameters through the bridge", params.len());
        if let Some(param) = params.iter().find(|p| !p.is_read_only() && p.max > p.min) {
            let value = param.max as f32;
            instance.set_param(param.id, value).unwrap();
            assert_eq!(instance.param_value(param.id), Some(value));
        }

        let takes_midi = unit.description.takes_midi();
        let (_, peak, errors, midi_out) = render(&mut instance, 16, takes_midi);
        println!("{id}: rendered, peak {peak}, render errors {errors}, MIDI out {midi_out}");

        match instance.save_state() {
            Ok(state) => {
                instance.load_state(&state).unwrap();
                println!("{id}: ClassInfo state round trip ({} bytes)", state.len());
            }
            Err(error) => println!("{id}: no ClassInfo state: {error}"),
        }
        let presets = instance.factory_presets();
        if let Some((number, _)) = presets.first() {
            instance.load_factory_preset(*number).unwrap();
        }
        println!("{id}: {} factory presets", presets.len());

        if instance.has_gui() {
            let handle = RawWindowHandle::AppKit(AppKitWindowHandle::new(
                std::ptr::NonNull::from(parent).cast(),
            ));
            let before = parent.subviews().count();
            match instance.create_gui(handle) {
                Ok(editor) => {
                    pump(0.2);
                    let (width, height) = editor.size();
                    assert!(width >= 20.0 && height >= 20.0, "{width} x {height}");
                    assert!(parent.subviews().count() > before);
                    drop(editor);
                    assert_eq!(parent.subviews().count(), before);
                    println!("{id}: view controller embedded ({width} x {height})");
                }
                Err(error) => println!("{id}: no view: {error}"),
            }
        } else {
            println!("{id}: no view controller");
        }
        drop(instance);

        // The same unit through AVAudioUnit: its AUAudioUnit's tree and document state.
        let mut through_av = AuInstance::instantiate(unit.description, av()).unwrap();
        let tree = through_av.v3_params().unwrap();
        println!("{id}: {} parameters in the AUParameterTree", tree.len());
        match through_av.save_document_state() {
            Ok(document) => {
                through_av.load_document_state(&document).unwrap();
                println!("{id}: document state round trip ({} bytes)", document.len());
            }
            Err(error) => println!("{id}: no document state: {error}"),
        }
        if through_av.supports_user_presets() {
            if let Some(param) = tree.iter().find(|p| p.max > p.min) {
                let address = param.address;
                let bridged = address as u32;
                user_presets_round_trip(&mut through_av, bridged, address);
            }
        } else {
            println!("{id}: keeps no user presets");
        }
        println!("test a_v3_unit_is_hosted_through_the_bridge ({id}) ... ok");
    }
}
