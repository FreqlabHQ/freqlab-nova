//! The editor: a WebKitGTK WebView (through wry) in a GtkPlug inside the host's window, or
//! in a window of its own, with the page's scripts, schemes and policies from the plugin.
//!
//! What Nova's wry patches do for WKWebView and WebView2, done here for WebKitGTK: the
//! window is painted in the editor's background before WebKit draws, a web process that
//! ends reloads the page (within a budget, then the plugin shows its notice), files and
//! links dragged in from other programs are refused, navigation stays on the editor's
//! origins and new windows are refused.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::time::Instant;

use gtk::glib;
use gtk::prelude::*;
use nova_ipc::{Frame, SharedMemory};
use nova_webview::remote::protocol::{EditorWindow, FromHelper, OpenEditor, Page, ToHelper};
use nova_webview::{
    ASSET_SCHEME, AssetServer, AssetSource, RestartBudget, scheme_origin, url_origin,
};
use webkit2gtk::WebViewExt as _;
use wry::{WebViewBuilderExtUnix, WebViewExtUnix};

use crate::keyboard::Keys;
use crate::x11::{self, X11};
use crate::{dialogs, link};

thread_local! {
    static EDITOR: RefCell<Option<Editor>> = const { RefCell::new(None) };
}

struct Editor {
    window: gtk::Window,
    /// The host's window, when embedded.
    parent: Option<x11::Window>,
    webview: wry::WebView,
    scale: Cell<f64>,
    responders: Rc<Responders>,
    keyboard: Rc<Keyboard>,
    /// Files from other apps may be dropped on the page (`ToHelper::SetFileDrops`).
    file_drops: Rc<Cell<bool>>,
    /// The files dragged out of the page now, by the drag that carries them.
    outgoing: Outgoing,
    /// The mouse button held on the page now, which a drag out starts from.
    pressed: Pressed,
}

/// A drag of files out of the page (`ToHelper::StartFileDrag`): its context and the files'
/// URIs, which the drop asks for.
type Outgoing = Rc<RefCell<Option<(gtk::gdk::DragContext, Vec<String>)>>>;

/// The press of the mouse button held on the page, and the button, until it is let go.
type Pressed = Rc<RefCell<Option<(gtk::gdk::Event, u32)>>>;

/// Scheme requests waiting for the plugin's answer.
#[derive(Default)]
struct Responders {
    waiting: RefCell<HashMap<u64, wry::RequestAsyncResponder>>,
    next: Cell<u64>,
}

/// The keyboard: the routing, and the focus the editor took from the host.
struct Keyboard {
    keys: RefCell<Keys>,
    x11: Option<X11>,
    /// The editor's own X11 window, once realized.
    own: Cell<Option<x11::Window>>,
    /// The window that had the focus when the editor took it.
    host: Cell<Option<x11::Window>>,
    /// Embedded editors manage the focus themselves; a floating one leaves it to the
    /// window manager.
    embedded: bool,
}

/// Builds the editor from the plugin's `Open`. `archive` is the bundle's shared memory.
pub(crate) fn open(open: OpenEditor, archive: Option<OwnedFd>) -> Result<(), String> {
    let window: gtk::Window = match &open.window {
        EditorWindow::Embedded { parent } => gtk::Plug::new(*parent as _).upcast(),
        EditorWindow::Floating { title, .. } => {
            let window = gtk::Window::new(gtk::WindowType::Toplevel);
            window.set_title(title);
            window.connect_delete_event(|window, _| {
                // The host decides whether the editor goes; until then it is only hidden.
                window.hide();
                link::send(&FromHelper::WindowClosed, &[]);
                glib::Propagation::Stop
            });
            window
        }
    };
    window.set_default_size(open.width as i32, open.height as i32);
    if let Some(color) = open.background {
        paint_background(&window, color);
    }

    let responders = Rc::new(Responders::default());
    let keyboard = Rc::new(Keyboard {
        keys: RefCell::new(Keys::new(open.keyboard_routing.clone())),
        x11: X11::new(),
        own: Cell::new(None),
        host: Cell::new(None),
        embedded: matches!(open.window, EditorWindow::Embedded { .. }),
    });
    let webview = build_webview(&open, archive, &window, &responders)?;
    let webkit = webview.webview();
    webkit.set_zoom_level(open.scale);
    recover_from_web_process_ends(&webkit);
    let file_drops = Rc::new(Cell::new(false));
    refuse_external_drops(&webkit, &file_drops);
    let outgoing = serve_outgoing_drags(&webkit);
    let pressed = track_presses(&webkit);
    route_keys(&webkit, &keyboard);

    let parent = match &open.window {
        EditorWindow::Embedded { parent } => Some(*parent as x11::Window),
        EditorWindow::Floating { .. } => None,
    };
    if open.visible {
        show(&window, parent, &keyboard);
    } else {
        window.realize();
    }
    if let EditorWindow::Floating {
        transient_for: Some(host),
        ..
    } = open.window
    {
        keep_above(&window, host as x11::Window);
    }
    keyboard.own.set(own_xid(&window));

    EDITOR.with(|editor| {
        *editor.borrow_mut() = Some(Editor {
            window,
            parent,
            webview,
            scale: Cell::new(open.scale),
            responders,
            keyboard,
            file_drops,
            outgoing,
            pressed,
        })
    });
    link::send(
        &FromHelper::Ready {
            webkit_version: webkit_version(),
        },
        &[],
    );
    Ok(())
}

/// The answer to a scheme request, the plugin's or the bundle's. A status or header that
/// can't go in a response makes it a 500, so the page's request fails instead of never
/// ending.
fn scheme_response<Name, Body>(
    status: u16,
    headers: Vec<(Name, String)>,
    body: Body,
) -> wry::http::Response<Body>
where
    Name: AsRef<str>,
    Body: Default,
{
    let mut response = wry::http::Response::builder().status(status);
    for (name, value) in headers {
        response = response.header(name.as_ref(), value);
    }
    response.body(body).unwrap_or_else(|error| {
        log::warn!("bad scheme response: {error}");
        let mut failed = wry::http::Response::new(Body::default());
        *failed.status_mut() = wry::http::StatusCode::INTERNAL_SERVER_ERROR;
        failed
    })
}

/// The WebKitGTK this helper loaded.
fn webkit_version() -> String {
    // SAFETY: plain getters with no arguments.
    let (major, minor, micro) = unsafe {
        (
            webkit2gtk::ffi::webkit_get_major_version(),
            webkit2gtk::ffi::webkit_get_minor_version(),
            webkit2gtk::ffi::webkit_get_micro_version(),
        )
    };
    format!("{major}.{minor}.{micro}")
}

fn build_webview(
    open: &OpenEditor,
    archive: Option<OwnedFd>,
    window: &gtk::Window,
    responders: &Rc<Responders>,
) -> Result<wry::WebView, String> {
    // The context outlives the WebView: both last as long as this process.
    let context: &'static mut wry::WebContext = Box::leak(Box::new(wry::WebContext::new(Some(
        open.data_directory.clone(),
    ))));
    let mut builder = wry::WebViewBuilder::new_with_web_context(context)
        .with_devtools(open.devtools)
        .with_visible(open.visible)
        .with_back_forward_navigation_gestures(false)
        .with_new_window_req_handler(|url, _| {
            log::warn!("blocked a new-window request for {url}");
            wry::NewWindowResponse::Deny
        })
        .with_on_page_load_handler(|event, _url| {
            link::send(
                &match event {
                    wry::PageLoadEvent::Started => FromHelper::PageLoadStarted,
                    wry::PageLoadEvent::Finished => FromHelper::PageLoadFinished,
                },
                &[],
            );
        });
    if let Some((r, g, b)) = open.background {
        builder = builder.with_background_color((r, g, b, 255));
    }
    for script in &open.init_scripts {
        builder = builder.with_initialization_script(script.clone());
    }
    let navigation = open.navigation.clone();
    builder = builder.with_navigation_handler(move |url| navigation.permits(&url));
    let ipc_origin = url_origin(&open.ipc_origin);
    builder = builder.with_ipc_handler(move |request: wry::http::Request<String>| {
        let origin = url_origin(&request.uri().to_string());
        if origin != ipc_origin {
            log::warn!("dropped IPC from a page outside the editor bundle: {origin}");
            return;
        }
        link::send(&FromHelper::Ipc(request.into_body()), &[]);
    });
    for scheme in &open.forwarded_schemes {
        let responders = responders.clone();
        let name = scheme.clone();
        builder = builder.with_asynchronous_custom_protocol(
            scheme.clone(),
            move |_webview, request, responder| {
                let id = responders.next.get();
                responders.next.set(id + 1);
                responders.waiting.borrow_mut().insert(id, responder);
                let headers = request
                    .headers()
                    .iter()
                    .map(|(header, value)| {
                        (
                            header.as_str().to_string(),
                            value.to_str().unwrap_or_default().to_string(),
                        )
                    })
                    .collect();
                link::send(
                    &FromHelper::SchemeRequest {
                        id,
                        scheme: name.clone(),
                        method: request.method().as_str().to_string(),
                        path: request.uri().path().to_string(),
                        headers,
                    },
                    &[],
                );
            },
        );
    }
    builder = match &open.page {
        Page::Assets { len, csp } => {
            let archive = archive.ok_or("the editor bundle's memory wasn't attached")?;
            let memory = SharedMemory::from_fd(archive, *len)
                .map_err(|error| format!("the editor bundle can't be read: {error}"))?;
            // The mapping lives as long as this process, which serves this one editor.
            let memory: &'static SharedMemory = Box::leak(Box::new(memory));
            // SAFETY: a mapping of `len` bytes that nothing writes any more.
            let bytes: &'static [u8] = unsafe { std::slice::from_raw_parts(memory.as_ptr(), *len) };
            let server = AssetServer::new(AssetSource::Zip(bytes), csp)?;
            builder
                .with_custom_protocol(ASSET_SCHEME.to_string(), move |_webview, request| {
                    let response = server.respond(request.method().as_str(), request.uri().path());
                    scheme_response(response.status, response.headers, response.body)
                })
                .with_url(format!("{}/", scheme_origin(ASSET_SCHEME)))
        }
        Page::Url(url) => builder.with_url(url),
        Page::Html(html) => builder.with_html(html),
    };
    builder
        .build_gtk(window)
        .map_err(|error| format!("WebKitGTK couldn't build the WebView: {error}"))
}

/// The window's own background, so the area WebKit hasn't drawn yet (at first, and while
/// the host resizes the window) is the editor's colour rather than GTK's theme's.
fn paint_background(window: &gtk::Window, (r, g, b): (u8, u8, u8)) {
    let provider = gtk::CssProvider::new();
    let css = format!("window {{ background-color: rgb({r}, {g}, {b}); }}");
    if provider.load_from_data(css.as_bytes()).is_ok() {
        window
            .style_context()
            .add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}

/// A web process that ends (crash, out of memory) reloads the page, within the budget;
/// past it the plugin is told and shows its notice.
fn recover_from_web_process_ends(webkit: &webkit2gtk::WebView) {
    let budget = RefCell::new(RestartBudget::default());
    webkit.connect_web_process_terminated(move |view, reason| {
        if budget.borrow_mut().try_spend(Instant::now()) {
            log::error!("the editor's web process ended ({reason:?}); reloading the page");
            // Not from inside WebKit's own signal.
            let view = view.clone();
            glib::idle_add_local_once(move || view.reload());
        } else {
            log::error!("the editor's web process keeps ending; giving up on reloads");
            link::send(&FromHelper::ContentProcessGaveUp, &[]);
        }
    });
}

/// Answers the drop of a drag of files out of the page with their URIs, for that drag only:
/// the page's own drags are WebKit's to fill.
fn serve_outgoing_drags(webkit: &webkit2gtk::WebView) -> Outgoing {
    let outgoing: Outgoing = Rc::default();
    webkit.connect_drag_data_get({
        let outgoing = outgoing.clone();
        move |_, context, data, _, _| {
            if let Some((ours, uris)) = outgoing.borrow().as_ref()
                && ours == context
            {
                let uris: Vec<&str> = uris.iter().map(String::as_str).collect();
                data.set_uris(&uris);
            }
        }
    });
    webkit.connect_drag_end({
        let outgoing = outgoing.clone();
        move |_, context| {
            if outgoing
                .borrow()
                .as_ref()
                .is_some_and(|(ours, _)| ours == context)
            {
                outgoing.replace(None);
            }
        }
    });
    outgoing
}

/// Keeps the press of the button held on the page, for a drag out to start from: GTK takes
/// the drag's pointer and grab time from it.
fn track_presses(webkit: &webkit2gtk::WebView) -> Pressed {
    let pressed: Pressed = Rc::default();
    webkit.connect_button_press_event({
        let pressed = pressed.clone();
        move |_, event| {
            // Not the second and third of a double or triple click: the first press holds.
            if event.event_type() == gtk::gdk::EventType::ButtonPress {
                pressed.replace(Some(((**event).clone(), event.button())));
            }
            glib::Propagation::Proceed
        }
    });
    webkit.connect_button_release_event({
        let pressed = pressed.clone();
        move |_, _| {
            pressed.replace(None);
            glib::Propagation::Proceed
        }
    });
    pressed
}

/// Starts dragging `paths` out of the page, from the button held now.
fn drag_files_out(
    webkit: &webkit2gtk::WebView,
    outgoing: &Outgoing,
    pressed: &Pressed,
    paths: &[String],
) {
    let Some((press, button)) = pressed.borrow().clone() else {
        log::warn!("the files couldn't be dragged out: no mouse button is held on the editor");
        return;
    };
    let uris: Vec<String> = paths
        .iter()
        .filter_map(|path| glib::filename_to_uri(path, None).ok())
        .map(|uri| uri.to_string())
        .collect();
    if uris.is_empty() {
        return;
    }
    let targets = gtk::TargetList::new(&[]);
    targets.add_uri_targets(0);
    // From the pointer as it is now, with the press's device and time.
    let context = webkit.drag_begin_with_coordinates(
        &targets,
        gtk::gdk::DragAction::COPY,
        button as i32,
        Some(&press),
        -1,
        -1,
    );
    match context {
        Some(context) => {
            outgoing.replace(Some((context, uris)));
        }
        None => log::warn!("the files couldn't be dragged out: GTK started no drag"),
    }
}

/// Refuses drags that start outside this process while file drops are off: a dropped file or
/// link would navigate the editor away. Drags inside the page have the WebView as their source
/// and go on. While drops are on, a drag from another app is left to WebKit, which gives the
/// page its drag events, and the paths of the files dropped are sent to the plugin.
fn refuse_external_drops(webkit: &webkit2gtk::WebView, file_drops: &Rc<Cell<bool>>) {
    // The drag from another app being dropped: only its own data, when it arrives, is the
    // drop's. A new drag forgets it.
    let dropping: Rc<RefCell<Option<gtk::gdk::DragContext>>> = Rc::default();
    webkit.connect_drag_motion({
        let file_drops = file_drops.clone();
        let dropping = dropping.clone();
        move |_, context, _, _, time| {
            if dropping
                .borrow()
                .as_ref()
                .is_some_and(|dropped| dropped != context)
            {
                dropping.replace(None);
            }
            if context.drag_get_source_widget().is_some() || file_drops.get() {
                return false;
            }
            context.drag_status(gtk::gdk::DragAction::empty(), time);
            true
        }
    });
    webkit.connect_drag_drop({
        let file_drops = file_drops.clone();
        let dropping = dropping.clone();
        move |_, context, _, _, time| {
            if context.drag_get_source_widget().is_some() {
                return false;
            }
            if file_drops.get() {
                dropping.replace(Some(context.clone()));
                return false;
            }
            context.drag_finish(false, false, time);
            true
        }
    });
    // After WebKit's own handler, which hands the drop to the page.
    webkit.connect_drag_data_received({
        let file_drops = file_drops.clone();
        move |_, context, _, _, data, _, _| {
            let ours = dropping.borrow().as_ref() == Some(context);
            if !ours {
                return;
            }
            dropping.replace(None);
            if !file_drops.get() {
                return;
            }
            let paths: Vec<String> = data
                .uris()
                .iter()
                .filter_map(|uri| glib::filename_from_uri(uri).ok())
                .map(|(path, _)| path.to_string_lossy().into_owned())
                .collect();
            if !paths.is_empty() {
                link::send(&FromHelper::FilesDropped(paths), &[]);
            }
        }
    });
}

fn route_keys(webkit: &webkit2gtk::WebView, keyboard: &Rc<Keyboard>) {
    for press in [true, false] {
        let keyboard = keyboard.clone();
        let handler = move |_: &webkit2gtk::WebView, event: &gtk::gdk::EventKey| {
            let route = keyboard.keys.borrow_mut().route(event);
            if route.to_host() {
                keyboard.forward(event);
            }
            if route.to_page() {
                glib::Propagation::Proceed
            } else {
                glib::Propagation::Stop
            }
        };
        if press {
            webkit.connect_key_press_event(handler);
        } else {
            webkit.connect_key_release_event(handler);
        }
    }
}

impl Keyboard {
    /// Re-sends a key the routing gives the host to the window that had the focus.
    fn forward(&self, event: &gtk::gdk::EventKey) {
        let (Some(x11), Some(host)) = (&self.x11, self.host.get()) else {
            return;
        };
        let key = x11::Key {
            press: event.event_type() == gtk::gdk::EventType::KeyPress,
            time: event.time(),
            state: event.state().bits(),
            keycode: event.hardware_keycode(),
        };
        x11.send_key(host, &key);
    }

    /// Takes the keyboard focus while the page wants keys, and gives it back after.
    fn follow_routing(&self, webkit: &webkit2gtk::WebView) {
        if !self.embedded {
            return;
        }
        let (Some(x11), Some(own)) = (&self.x11, self.own.get()) else {
            return;
        };
        let wants = self.keys.borrow().page_wants_keys();
        let focused = x11.focused();
        if wants && focused != own {
            self.host.set(Some(focused));
            x11.focus(own);
            webkit.grab_focus();
        } else if !wants && focused == own {
            self.give_back();
        }
    }

    fn give_back(&self) {
        let (Some(x11), Some(own)) = (&self.x11, self.own.get()) else {
            return;
        };
        if x11.focused() != own {
            return;
        }
        if let Some(host) = self.host.take() {
            x11.focus(host);
        }
    }
}

fn own_xid(window: &gtk::Window) -> Option<x11::Window> {
    window
        .window()?
        .downcast::<gdkx11::X11Window>()
        .ok()
        .map(|window| window.xid() as x11::Window)
}

fn show(window: &gtk::Window, parent: Option<x11::Window>, keyboard: &Keyboard) {
    window.show_all();
    match parent {
        Some(_) => {
            if let (Some(x11), Some(own)) = (&keyboard.x11, own_xid(window)) {
                x11.map(own);
            }
        }
        // A floating editor shown again (the host's "show" after the user closed it)
        // comes to the front.
        None => window.present(),
    }
}

/// Keeps a floating editor above the host's window `host`.
fn keep_above(window: &gtk::Window, host: x11::Window) {
    let Some(display) = gtk::gdk::Display::default()
        .and_then(|display| display.downcast::<gdkx11::X11Display>().ok())
    else {
        return;
    };
    let foreign = gdkx11::X11Window::foreign_new_for_display(&display, host as _);
    if let Some(own) = window.window() {
        own.set_transient_for(&foreign.upcast());
    }
}

/// The host's top-level window as a GDK window, for dialogs to stay above.
fn host_toplevel(editor: &Editor) -> Option<gtk::gdk::Window> {
    let parent = editor.parent?;
    let x11 = editor.keyboard.x11.as_ref()?;
    let display = gtk::gdk::Display::default()?
        .downcast::<gdkx11::X11Display>()
        .ok()?;
    let toplevel = x11.toplevel_of(parent);
    Some(gdkx11::X11Window::foreign_new_for_display(&display, toplevel as _).upcast())
}

/// One message from the plugin, on GTK's thread.
pub(crate) fn handle(message: ToHelper, frame: Frame) {
    EDITOR.with(|editor| {
        let editor = editor.borrow();
        let Some(editor) = editor.as_ref() else {
            return;
        };
        editor.handle(message, frame);
    });
}

impl Editor {
    fn handle(&self, message: ToHelper, frame: Frame) {
        let result = match message {
            ToHelper::Open(_) => {
                log::warn!("a second Open was ignored");
                Ok(())
            }
            ToHelper::EvaluateScript(script) => self.webview.evaluate_script(&script),
            ToHelper::LoadHtml(html) => self.webview.load_html(&html),
            ToHelper::Reload => self.webview.reload(),
            ToHelper::SetSize {
                width,
                height,
                logical,
            } => {
                let factor = if logical { self.scale.get() } else { 1.0 };
                self.window.resize(
                    (width * factor).round().max(1.0) as i32,
                    (height * factor).round().max(1.0) as i32,
                );
                Ok(())
            }
            ToHelper::SetScale(scale) => {
                self.scale.set(scale);
                self.webview.webview().set_zoom_level(scale);
                Ok(())
            }
            ToHelper::SetVisible(visible) => {
                if visible {
                    show(&self.window, self.parent, &self.keyboard);
                } else {
                    self.keyboard.give_back();
                    self.window.hide();
                }
                Ok(())
            }
            ToHelper::FocusParent => {
                self.keyboard.give_back();
                Ok(())
            }
            ToHelper::SetKeyboardRouting(routing) => {
                self.keyboard.keys.borrow_mut().set_routing(routing);
                self.keyboard.follow_routing(&self.webview.webview());
                Ok(())
            }
            ToHelper::SchemeResponse {
                id,
                status,
                headers,
            } => {
                // Taken out first: responding can start the page's next request.
                let responder = self.responders.waiting.borrow_mut().remove(&id);
                if let Some(responder) = responder {
                    responder.respond(scheme_response(status, headers, frame.payload));
                }
                Ok(())
            }
            ToHelper::ShowFileDialog { id, request } => {
                let floating = self.parent.is_none().then_some(&self.window);
                dialogs::show(id, request, floating, host_toplevel(self));
                Ok(())
            }
            ToHelper::SetTitle(title) => {
                self.window.set_title(&title);
                Ok(())
            }
            ToHelper::SetFileDrops(on) => {
                self.file_drops.set(on);
                Ok(())
            }
            ToHelper::StartFileDrag(paths) => {
                drag_files_out(
                    &self.webview.webview(),
                    &self.outgoing,
                    &self.pressed,
                    &paths,
                );
                Ok(())
            }
        };
        if let Err(error) = result {
            log::warn!("WebView operation failed: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::scheme_response;

    #[test]
    fn a_scheme_response_carries_the_plugins_status_headers_and_body() {
        let headers = vec![("content-type".to_string(), "text/css".to_string())];
        let response = scheme_response(206, headers, b"body".to_vec());
        assert_eq!(response.status().as_u16(), 206);
        assert_eq!(response.headers()["content-type"], "text/css");
        assert_eq!(response.body(), b"body");
    }

    #[test]
    fn a_scheme_response_that_cant_be_built_is_a_500() {
        let bad_status = scheme_response(1000, Vec::<(&str, _)>::new(), b"body".to_vec());
        assert_eq!(bad_status.status().as_u16(), 500);
        assert!(bad_status.body().is_empty());

        let bad_header = vec![("not a header name".to_string(), "x".to_string())];
        assert_eq!(
            scheme_response(200, bad_header, Vec::<u8>::new())
                .status()
                .as_u16(),
            500
        );
    }
}
