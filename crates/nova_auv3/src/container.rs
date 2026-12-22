//! The iOS container app: the extension's own program, run as an app when it isn't inside
//! an `.appex`. An AUv3 must ship in an app; this one says what the extension is and how to
//! open it, and, launched with `--auv3-self-test`, hosts its own extension out of process
//! (as GarageBand or AUM would), renders a few blocks and reports on stdout, which is how the
//! simulator smoke test (`xcrun simctl launch --console`) checks a build.

use std::ffi::{CString, c_char, c_int, c_void};
use std::ptr::NonNull;
use std::sync::OnceLock;

use block2::RcBlock;
use nova_au_common::entry::AuEntry;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{msg_send, sel};
use objc2_audio_toolbox::{AUAudioUnit, AudioComponentInstantiationOptions};
use objc2_foundation::{NSError, NSPoint, NSRect, NSSize, NSString};

use crate::sys::*;

/// The flag that makes the app test its extension and quit.
const SELF_TEST: &str = "--auv3-self-test";
/// Frames per block, and blocks rendered, by the self-test.
const FRAMES: u32 = 256;
const BLOCKS: usize = 16;

static ENTRY: OnceLock<&'static AuEntry> = OnceLock::new();

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {
    fn UIApplicationMain(
        argc: c_int,
        argv: *mut *mut c_char,
        principal: *mut NSString,
        delegate: *mut NSString,
    ) -> c_int;
}

/// Runs the container app; returns its exit status.
pub(crate) fn run(entry: &'static AuEntry, class_prefix: &str, argv: &mut [*mut c_char]) -> c_int {
    let _ = ENTRY.set(entry);
    let Some(delegate) = delegate_class(&format!("{class_prefix}_AppDelegate")) else {
        log::error!("auv3: the container's app delegate could not be registered");
        return 1;
    };
    let delegate = NSString::from_str(delegate.name().to_str().unwrap_or_default());
    let argc = c_int::try_from(argv.len().saturating_sub(1)).unwrap_or(c_int::MAX);
    // SAFETY: argc and a null-terminated argv that outlive the call, and our delegate class.
    unsafe {
        UIApplicationMain(
            argc,
            argv.as_mut_ptr(),
            std::ptr::null_mut(),
            Retained::as_ptr(&delegate).cast_mut(),
        )
    }
}

fn delegate_class(name: &str) -> Option<&'static AnyClass> {
    let name = CString::new(name).ok()?;
    if let Some(existing) = AnyClass::get(&name) {
        return Some(existing);
    }
    let mut builder = ClassBuilder::new(&name, AnyClass::get(c"UIResponder")?)?;
    builder.add_ivar::<*mut AnyObject>(c"novaWindow");
    // SAFETY: the function has the signature of the method it implements.
    unsafe {
        builder.add_method(
            sel!(application:didFinishLaunchingWithOptions:),
            did_finish_launching as unsafe extern "C-unwind" fn(_, _, _, _) -> _,
        );
    }
    Some(builder.register())
}

unsafe extern "C-unwind" fn did_finish_launching(
    this: *mut AnyObject,
    _sel: Sel,
    _application: *mut AnyObject,
    _options: *mut AnyObject,
) -> Bool {
    nova_au_common::guard("auv3 didFinishLaunching", Bool::YES, || {
        // SAFETY: UIKit calls our delegate on the main thread.
        let delegate = unsafe { &*this };
        show_window(delegate);
        if std::env::args().any(|argument| argument == SELF_TEST) {
            self_test();
        }
        Bool::YES
    })
}

/// A window with one label: the plugin's name and where to open it.
fn show_window(delegate: &AnyObject) {
    let Some(entry) = ENTRY.get() else {
        return;
    };
    let name = entry
        .descriptor(0)
        .map_or_else(|| "This plugin".to_owned(), |plugin| plugin.name.to_owned());
    let text = NSString::from_str(&format!(
        "{name} is an Audio Unit extension.\n\nOpen it in an app that hosts Audio Units, such as GarageBand, Logic Pro or AUM."
    ));
    let (Some(window_class), Some(controller_class), Some(label_class), Some(screen_class)) = (
        AnyClass::get(c"UIWindow"),
        AnyClass::get(c"UIViewController"),
        AnyClass::get(c"UILabel"),
        AnyClass::get(c"UIScreen"),
    ) else {
        return;
    };
    // SAFETY: plain UIKit objects made and wired on the main thread; the window is kept in
    // the delegate's ivar for the app's life.
    unsafe {
        let screen: *mut AnyObject = msg_send![screen_class, mainScreen];
        let bounds: NSRect = msg_send![screen, bounds];
        let window: *mut AnyObject = msg_send![window_class, alloc];
        let window: *mut AnyObject = msg_send![window, initWithFrame: bounds];
        let controller: *mut AnyObject = msg_send![controller_class, new];
        let view: *mut AnyObject = msg_send![controller, view];
        let background: *mut AnyObject = msg_send![
            AnyClass::get(c"UIColor").expect("UIKit"),
            systemBackgroundColor
        ];
        let _: () = msg_send![view, setBackgroundColor: background];
        let inset = NSRect::new(
            NSPoint::new(24.0, 0.0),
            NSSize::new(bounds.size.width - 48.0, bounds.size.height),
        );
        let label: *mut AnyObject = msg_send![label_class, alloc];
        let label: *mut AnyObject = msg_send![label, initWithFrame: inset];
        let _: () = msg_send![label, setText: &*text];
        let _: () = msg_send![label, setNumberOfLines: 0isize];
        // NSTextAlignmentCenter.
        let _: () = msg_send![label, setTextAlignment: 1isize];
        let _: () = msg_send![view, addSubview: label];
        let _: () = msg_send![label, release];
        let _: () = msg_send![window, setRootViewController: controller];
        let _: () = msg_send![controller, release];
        let _: () = msg_send![window, makeKeyAndVisible];
        if let Some(ivar) = delegate.class().instance_variable(c"novaWindow") {
            *ivar.load_ptr::<*mut AnyObject>(delegate) = window;
        }
    }
}

/// Instantiates the extension's first unit out of process, renders, saves and restores its
/// state, and exits: 0 when every step worked. Each step prints an `AUV3-SELF-TEST` line.
fn self_test() {
    let Some(description) = ENTRY
        .get()
        .and_then(|entry| entry.descriptor(0))
        .and_then(|plugin| plugin.auv2)
        .map(|au| AudioComponentDescription {
            componentType: u32::from_be_bytes(au.plugin_type),
            componentSubType: u32::from_be_bytes(au.plugin_subtype),
            componentManufacturer: u32::from_be_bytes(au.manufacturer_code),
            componentFlags: 0,
            componentFlagsMask: 0,
        })
    else {
        report_and_exit(false, "the plugin has no AU codes");
    };
    let completion = RcBlock::new(move |unit: *mut AUAudioUnit, error: *mut NSError| {
        // SAFETY: the system's unit for the call, or null with an error.
        match unsafe { unit.as_ref() } {
            Some(unit) => {
                let passed = nova_au_common::guard("auv3 self-test", false, || exercise(unit));
                if !passed {
                    report_and_exit(false, "the unit failed");
                }
                show_editor(unit);
            }
            None => {
                // SAFETY: the system's error, or null.
                let error = unsafe { error.as_ref() }.map(|error| error.to_string());
                report_and_exit(false, &format!("instantiation failed: {error:?}"));
            }
        }
    });
    println!(
        "AUV3-SELF-TEST instantiating {}",
        nova_au_common::sys::four_cc(description.componentSubType)
    );
    // SAFETY: a plain description and a completion block the call copies.
    unsafe {
        AUAudioUnit::instantiateWithComponentDescription_options_completionHandler(
            description,
            AudioComponentInstantiationOptions::LoadOutOfProcess,
            &completion,
        );
    }
}

/// Asks the unit for its view controller and puts its view in the app's window, as a host
/// shows an editor; the test ends a few seconds later, once the editor had time to load
/// (the extension's log says when its page finished).
fn show_editor(unit: &AUAudioUnit) {
    let completion = RcBlock::new(|controller: *mut AnyObject| {
        nova_au_common::guard("auv3 view controller", (), || {
            // SAFETY: the system's view controller, or nil, on the main thread.
            match unsafe { controller.as_ref() } {
                // SAFETY: UIKit messages to the live view controller, the application and
                // its key window, on the main thread where the completion runs; every
                // object the messages return is checked for nil before it is used.
                Some(controller) => unsafe {
                    let view: *mut AnyObject = msg_send![controller, view];
                    let preferred: NSSize = msg_send![controller, preferredContentSize];
                    println!(
                        "AUV3-SELF-TEST view controller: preferred {} x {}",
                        preferred.width, preferred.height
                    );
                    let application: *mut AnyObject = msg_send![
                        AnyClass::get(c"UIApplication").expect("UIKit"),
                        sharedApplication
                    ];
                    let window: *mut AnyObject = msg_send![application, keyWindow];
                    if let (Some(window), Some(view)) = (window.as_ref(), view.as_ref()) {
                        let root: *mut AnyObject = msg_send![window, rootViewController];
                        let root_view: *mut AnyObject = msg_send![root, view];
                        // The extension's preferred size reaches this side a moment
                        // later; until then the view takes the window's width.
                        let bounds: NSRect = msg_send![root_view, bounds];
                        let size = if preferred.width > 0.0 && preferred.height > 0.0 {
                            preferred
                        } else {
                            NSSize::new(bounds.size.width, bounds.size.height * 0.5)
                        };
                        let frame = NSRect::new(NSPoint::new(0.0, 80.0), size);
                        let _: () = msg_send![view, setFrame: frame];
                        let _: () = msg_send![root_view, addSubview: view];
                    }
                },
                None => println!("AUV3-SELF-TEST view controller: none"),
            }
        });
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(3));
            report_and_exit(true, "done");
        });
    });
    // SAFETY: CoreAudioKit's `-[AUAudioUnit requestViewControllerWithCompletionHandler:]`;
    // the block is copied.
    unsafe {
        let _: () = msg_send![unit, requestViewControllerWithCompletionHandler: &*completion];
    }
}

fn report_and_exit(passed: bool, detail: &str) -> ! {
    println!(
        "AUV3-SELF-TEST {} ({detail})",
        if passed { "PASS" } else { "FAIL" }
    );
    std::process::exit(if passed { 0 } else { 1 })
}

/// The test of one unit; true when every step worked.
fn exercise(unit: &AUAudioUnit) -> bool {
    // SAFETY: the unit the system made, used from its completion as AVAudioEngine would.
    unsafe {
        let parameters: usize = unit
            .parameterTree()
            .map_or(0, |tree| tree.allParameters().count());
        println!("AUV3-SELF-TEST parameters={parameters}");
        unit.setMaximumFramesToRender(FRAMES);
        if let Err(error) = unit.allocateRenderResourcesAndReturnError() {
            println!("AUV3-SELF-TEST allocate failed: {error}");
            return false;
        }
        let instrument = matches!(
            &unit.componentDescription().componentType.to_be_bytes(),
            b"aumu" | b"aumi"
        );
        if instrument && let Some(schedule) = unit.scheduleMIDIEventBlock().as_ref() {
            let note = [0x90u8, 60, 100];
            // AUEventSampleTimeImmediate: at the start of the next render.
            schedule.call((
                EVENT_SAMPLE_TIME_IMMEDIATE,
                0,
                3,
                NonNull::from(&note).cast(),
            ));
        }
        let peak = render(unit);
        println!("AUV3-SELF-TEST rendered {BLOCKS} blocks, peak={peak}");
        let state = unit.fullState();
        let restored = state.is_some();
        if let Some(state) = state {
            unit.setFullState(Some(&state));
        }
        println!("AUV3-SELF-TEST state round trip: {restored}");
        unit.deallocateRenderResources();
        peak.is_finite() && restored && (!instrument || peak > 0.0)
    }
}

/// Renders `BLOCKS` blocks of a sine through the unit; returns the output's peak.
///
/// # Safety
///
/// `unit`'s render resources must be allocated.
unsafe fn render(unit: &AUAudioUnit) -> f32 {
    const CHANNELS: usize = 2;
    // The phase lives in a cell: blocks are `Fn`.
    let phase = std::cell::Cell::new(0.0f32);
    let pull = RcBlock::new(
        move |_flags: NonNull<objc2_audio_toolbox::AudioUnitRenderActionFlags>,
              _time: NonNull<AudioTimeStamp>,
              frames: u32,
              _bus: isize,
              list: NonNull<AudioBufferList>|
              -> i32 {
            // SAFETY: the unit's list of buffers for the call, which we fill.
            unsafe {
                let list = list.as_ptr();
                let buffers = std::slice::from_raw_parts_mut(
                    std::ptr::addr_of_mut!((*list).mBuffers).cast::<AudioBuffer>(),
                    (*list).mNumberBuffers as usize,
                );
                let start = phase.get();
                for buffer in buffers {
                    if buffer.mData.is_null() {
                        continue;
                    }
                    let samples =
                        std::slice::from_raw_parts_mut(buffer.mData.cast::<f32>(), frames as usize);
                    for (index, sample) in samples.iter_mut().enumerate() {
                        *sample = 0.25 * (start + index as f32 * 0.0628).sin();
                    }
                }
                phase.set(start + frames as f32 * 0.0628);
            }
            0
        },
    );
    let mut storage = vec![0.0f32; CHANNELS * FRAMES as usize];
    // The list header and two buffers, as 8-byte words.
    let mut list_words = [0u64; 1 + 2 * CHANNELS];
    let list = list_words.as_mut_ptr().cast::<AudioBufferList>();
    let mut peak = 0.0f32;
    // SAFETY: the unit's render block, called with buffers we own for each block.
    unsafe {
        let Some(render) = unit.renderBlock().as_ref() else {
            return f32::NAN;
        };
        for block in 0..BLOCKS {
            (*list).mNumberBuffers = CHANNELS as u32;
            let buffers = std::slice::from_raw_parts_mut(
                std::ptr::addr_of_mut!((*list).mBuffers).cast::<AudioBuffer>(),
                CHANNELS,
            );
            for (channel, buffer) in buffers.iter_mut().enumerate() {
                *buffer = AudioBuffer {
                    mNumberChannels: 1,
                    mDataByteSize: FRAMES * 4,
                    mData: storage[channel * FRAMES as usize..]
                        .as_mut_ptr()
                        .cast::<c_void>(),
                };
            }
            let mut flags = objc2_audio_toolbox::AudioUnitRenderActionFlags(0);
            let time = AudioTimeStamp {
                mSampleTime: (block as u32 * FRAMES) as f64,
                mFlags: AudioTimeStampFlags::SampleTimeValid,
                ..std::mem::zeroed()
            };
            let status = render.call((
                NonNull::from(&mut flags),
                NonNull::from(&time),
                FRAMES,
                0,
                NonNull::new_unchecked(list),
                RcBlock::as_ptr(&pull),
            ));
            if status != 0 {
                println!("AUV3-SELF-TEST render failed: {status}");
                return f32::NAN;
            }
            for buffer in buffers.iter() {
                let samples =
                    std::slice::from_raw_parts(buffer.mData.cast::<f32>(), FRAMES as usize);
                peak = samples
                    .iter()
                    .fold(peak, |peak, sample| peak.max(sample.abs()));
            }
        }
    }
    peak
}
