//! The plugin side of the helper, against this test binary playing the helper: run with
//! `NOVA_TEST_FAKE_HELPER` set, the `fake_helper` test speaks the protocol on the socket
//! (`nova_gui_host::helper::HELPER_SOCKET_FD`) and checks what the plugin sends. It answers
//! `PageLoadFinished` only once every check passed, and exits with 1 when one fails.

use std::num::NonZeroU32;
use std::os::fd::FromRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use nova_gui_host::helper::HELPER_SOCKET_FD;
use nova_ipc::Channel;
use raw_window_handle::{HandleError, WindowHandle, XcbWindowHandle};
use wxp::keyboard::{AcceleratorDestination, KeyEventDestination, WebViewAcceleratorDelivery};

use super::*;
use crate::{
    ASSET_SCHEME, AssetResponse, AssetServer, AssetSource, ContentSecurityPolicy, NavigationPolicy,
    scheme_origin,
};

const ROLE: &str = "NOVA_TEST_FAKE_HELPER";
const PARENT: u32 = 0x40_0007;

#[test]
fn fake_helper() {
    let Some(role) = std::env::var_os(ROLE) else {
        return;
    };
    // SAFETY: the plugin passes its socket at this descriptor.
    let stream = unsafe { UnixStream::from_raw_fd(HELPER_SOCKET_FD) };
    let mut channel = Channel::from_stream(stream).unwrap();
    if role == "crash" {
        std::process::exit(1);
    }
    let check = |ok: bool, what: &str| {
        if !ok {
            eprintln!("fake helper: {what}");
            std::process::exit(1);
        }
    };
    let recv = |channel: &mut Channel| {
        let frame = channel.recv(Some(Duration::from_secs(20))).unwrap();
        let message: ToHelper = protocol::decode(&frame).unwrap();
        (message, frame)
    };

    let (message, mut frame) = recv(&mut channel);
    let ToHelper::Open(open) = message else {
        panic!("Open first");
    };
    check(
        open.window
            == EditorWindow::Embedded {
                parent: u64::from(PARENT),
            },
        "the editor goes into the host's window",
    );
    check(open.ipc_origin == scheme_origin(ASSET_SCHEME), "IPC origin");
    check(
        open.forwarded_schemes.contains(&"test-scheme".to_string())
            && open
                .forwarded_schemes
                .contains(&wxp::CHANNEL_SCHEME.to_string()),
        "forwarded schemes",
    );
    check(
        open.init_scripts[0].contains("__WXP_INTERNALS__"),
        "wxp's bridge runs first",
    );
    let Page::Assets { len, .. } = open.page else {
        panic!("the bundle");
    };
    check(frame.fds.len() == 1, "the bundle's memory is attached");
    let memory = SharedMemory::from_fd(frame.fds.remove(0), len).unwrap();
    // SAFETY: a mapping of `len` bytes.
    let bundle = unsafe { std::slice::from_raw_parts(memory.as_ptr(), len) };
    check(bundle.starts_with(b"PK"), "the bundle is the zip");

    protocol::send(
        &mut channel,
        &FromHelper::Ready {
            webkit_version: "2.48.0".into(),
        },
        &[],
        &[],
    )
    .unwrap();
    protocol::send(&mut channel, &FromHelper::PageLoadStarted, &[], &[]).unwrap();
    protocol::send(
        &mut channel,
        &FromHelper::SchemeRequest {
            id: 1,
            scheme: "test-scheme".into(),
            method: "GET".into(),
            path: "/levels".into(),
            headers: Vec::new(),
        },
        &[],
        &[],
    )
    .unwrap();
    protocol::send(
        &mut channel,
        &FromHelper::Ipc(
            r#"{"cmd":"test.echo","callback":5,"error":6,"inner":{"value":"hi"}}"#.into(),
        ),
        &[],
        &[],
    )
    .unwrap();

    let mut answered_scheme = false;
    let mut answered_invoke = false;
    let mut asked_dialog = false;
    while !(answered_scheme && answered_invoke && asked_dialog) {
        let (message, frame) = recv(&mut channel);
        match message {
            ToHelper::SchemeResponse { id, status, .. } => {
                check(
                    id == 1 && status == 200 && frame.payload == b"levels at /levels",
                    "the scheme's answer",
                );
                answered_scheme = true;
            }
            ToHelper::EvaluateScript(script) => {
                check(
                    script.contains("invoke[5]") && script.contains("\"hi\""),
                    "the invoke's answer",
                );
                answered_invoke = true;
            }
            ToHelper::ShowFileDialog { id, request } => {
                check(
                    request.save && request.title.as_deref() == Some("Export"),
                    "the dialog",
                );
                protocol::send(
                    &mut channel,
                    &FromHelper::FileDialogResult {
                        id,
                        paths: vec!["/home/user/preset.json".into()],
                    },
                    &[],
                    &[],
                )
                .unwrap();
                asked_dialog = true;
            }
            _ => {}
        }
    }
    protocol::send(&mut channel, &FromHelper::PageLoadFinished, &[], &[]).unwrap();
    // The plugin closes the editor: the socket ends.
    while channel.recv(None).is_ok() {}
}

struct X11Parent;

impl HasWindowHandle for X11Parent {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let raw = RawWindowHandle::Xcb(XcbWindowHandle::new(NonZeroU32::new(PARENT).unwrap()));
        // SAFETY: a made-up window id the fake helper only compares.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

/// A program that runs this test binary as the fake helper in `role`, whatever arguments
/// the plugin passes.
fn fake_helper_program(role: &str) -> HelperProgram {
    let script =
        std::env::temp_dir().join(format!("nova-fake-helper-{role}-{}.sh", std::process::id()));
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nexport {ROLE}={role}\nexec '{}' remote::tests::fake_helper --exact --test-threads=1\n",
            std::env::current_exe().unwrap().display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    HelperProgram::Path(script)
}

fn bundle() -> &'static [u8] {
    let dir = std::env::temp_dir().join(format!("nova-fake-helper-ui-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("index.html"),
        "<!doctype html><title>editor</title>",
    )
    .unwrap();
    let zip = dir.with_extension("zip");
    nova_build::write_ui_archive(&dir, &zip).unwrap();
    std::fs::read(&zip).unwrap().leak()
}

fn config(events: WebViewEvents) -> WebViewConfig {
    let csp = ContentSecurityPolicy::default();
    let server = AssetServer::new(AssetSource::Zip(bundle()), &csp).unwrap();
    let scheme: SchemeHandler = Arc::new(|_method, path| AssetResponse {
        status: 200,
        headers: vec![("Content-Type", "text/plain".into())],
        body: format!("levels at {path}").into_bytes().into(),
    });
    WebViewConfig {
        data_directory: PathBuf::from("/nonexistent"),
        bounds: WebViewBounds::Physical {
            width: 640,
            height: 480,
        },
        source: PageSource::Assets(server),
        devtools: false,
        context_menu: false,
        navigation: NavigationPolicy::new(&scheme_origin(ASSET_SCHEME), &[]),
        keyboard_routing: KeyboardRouting::new(
            KeyEventDestination::Parent,
            AcceleratorDestination::WebView(WebViewAcceleratorDelivery::PlatformDefault),
        ),
        background: Some((21, 22, 28)),
        schemes: vec![("test-scheme".into(), scheme)],
        init_scripts: Vec::new(),
        events,
    }
}

async fn until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        RunLoop::delay(Duration::from_millis(5)).await.unwrap();
    }
}

#[test]
fn an_editor_in_a_helper_relays_its_page_and_hears_the_helper_end() {
    run_loop_test_utils::run_async(async {
        let events = WebViewEvents::default();
        let commands = Rc::new(CommandHandler::new());
        commands.register_sync("test.echo", |ctx| ctx.arg::<String>("value"));
        let webview = HelperBackend::new(fake_helper_program("relay"))
            .create(&X11Parent, config(events.clone()), commands)
            .unwrap();
        let dialogs = webview.file_dialogs().expect("the helper shows dialogs");
        let picked = dialogs.show(FileDialogRequest {
            title: Some("Export".into()),
            save: true,
            ..FileDialogRequest::default()
        });
        assert_eq!(picked.await, ["/home/user/preset.json"]);
        let page_load = webview.page_load();
        until("every check in the helper", || {
            page_load.state() == PageLoadState::Finished
        })
        .await;
        assert!(events.take().is_empty(), "nothing went wrong");
        drop(webview);

        let webview = HelperBackend::new(fake_helper_program("crash"))
            .create(
                &X11Parent,
                config(events.clone()),
                Rc::new(CommandHandler::new()),
            )
            .unwrap();
        let mut heard = Vec::new();
        until("the crash", || {
            heard.extend(events.take());
            !heard.is_empty()
        })
        .await;
        assert_eq!(heard, [WebViewEvent::BrowserProcessExited]);
        assert!(
            webview.dispatch().eval("1".into()).is_err(),
            "a dead helper refuses work"
        );
    });
}

#[test]
fn only_messages_that_set_a_state_give_way_to_a_newer_one() {
    let size = |width| ToHelper::SetSize {
        width,
        height: 10.0,
        logical: true,
    };
    assert_eq!(latest_wins(&size(1.0)), latest_wins(&size(2.0)));
    let states = [
        latest_wins(&size(1.0)),
        latest_wins(&ToHelper::SetScale(2.0)),
        latest_wins(&ToHelper::SetVisible(false)),
        latest_wins(&ToHelper::SetKeyboardRouting(KeyboardRouting::new(
            KeyEventDestination::Parent,
            AcceleratorDestination::WebView(WebViewAcceleratorDelivery::PlatformDefault),
        ))),
        latest_wins(&ToHelper::SetTitle("Editor".into())),
    ];
    for (index, state) in states.iter().enumerate() {
        assert!(state.is_some());
        assert!(
            !states[..index].contains(state),
            "each state has a slot of its own"
        );
    }
    // Each of these carries something the page or the user is owed.
    for delivered in [
        ToHelper::EvaluateScript("window.x = 1".into()),
        ToHelper::LoadHtml("<p>".into()),
        ToHelper::Reload,
        ToHelper::FocusParent,
        ToHelper::SchemeResponse {
            id: 1,
            status: 200,
            headers: Vec::new(),
        },
    ] {
        assert_eq!(latest_wins(&delivered), None, "{delivered:?}");
    }
}

#[test]
fn messages_the_gui_thread_has_not_taken_are_bounded() {
    let pending = Arc::new(Pending::default());
    let mut slots: Vec<_> = (0..MAX_QUEUED_MESSAGES)
        .map(|_| pending.admit().expect("room"))
        .collect();
    assert!(
        pending.admit().is_none(),
        "the GUI thread is too far behind"
    );
    assert!(pending.admit().is_none());
    // The GUI thread takes one: there is room for one more, and no further.
    slots.pop();
    let admitted = pending.admit();
    assert!(admitted.is_some());
    assert!(pending.admit().is_none());
    drop(admitted);
    drop(slots);
    assert_eq!(pending.count.load(Ordering::Acquire), 0);
}
