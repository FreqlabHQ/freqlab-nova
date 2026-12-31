// [Freqlab Nova] Dragging files out of the webview to other apps (a rendered sample onto a
// DAW's track), as the page asks while the mouse button is down.

use std::{
  path::PathBuf,
  ptr,
  sync::atomic::{AtomicBool, Ordering},
};

use windows::{
  core::{implement, BOOL, HRESULT, HSTRING, PCWSTR},
  Win32::{
    Foundation::{DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HMODULE, S_OK},
    System::{
      Com::{CoTaskMemFree, IDataObject},
      LibraryLoader::{
        GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN,
      },
      Ole::{
        DoDragDrop, IDropSource, IDropSource_Impl, OleInitialize, OleUninitialize, DROPEFFECT,
        DROPEFFECT_COPY,
      },
      SystemServices::{MK_LBUTTON, MK_RBUTTON, MODIFIERKEYS_FLAGS},
    },
    UI::{
      Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON},
      Shell::{
        BHID_DataObject, Common::ITEMIDLIST, IShellItemArray, SHCreateShellItemArrayFromIDLists,
        SHParseDisplayName,
      },
    },
  },
};

/// Drops when the button is let go, cancels on Escape.
#[implement(IDropSource)]
struct DropSource;

#[allow(non_snake_case)]
impl IDropSource_Impl for DropSource_Impl {
  fn QueryContinueDrag(&self, escape_pressed: BOOL, key_state: MODIFIERKEYS_FLAGS) -> HRESULT {
    if escape_pressed.as_bool() {
      DRAGDROP_S_CANCEL
    } else if key_state.0 & (MK_LBUTTON.0 | MK_RBUTTON.0) == 0 {
      DRAGDROP_S_DROP
    } else {
      S_OK
    }
  }

  fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
    DRAGDROP_S_USEDEFAULTCURSORS
  }
}

/// A drag of files out is running (one at a time, as there is one pointer).
static DRAGGING: AtomicBool = AtomicBool::new(false);

/// Starts dragging `paths` while a mouse button is held. The drag runs on a thread of its
/// own, with OLE initialised there: `DoDragDrop` runs a modal loop until the drop, which on
/// the UI thread would run the host's and the editor's messages inside this call.
pub(crate) fn start_file_drag(paths: &[PathBuf]) -> crate::Result<()> {
  // Physical buttons (either, for swapped buttons); without one held, the drag would drop
  // at once onto whatever is under the pointer.
  // SAFETY: plain state queries.
  let held = unsafe {
    GetAsyncKeyState(VK_LBUTTON.0.into()) < 0 || GetAsyncKeyState(VK_RBUTTON.0.into()) < 0
  };
  if !held {
    return Err(crate::Error::Io(std::io::Error::other(
      "a drag starts only while the mouse button is held",
    )));
  }
  if paths.is_empty() {
    return Ok(());
  }
  if DRAGGING.swap(true, Ordering::AcqRel) {
    return Err(crate::Error::Io(std::io::Error::other(
      "a drag is already running",
    )));
  }
  // The drag thread runs this library's code: keep it loaded even if the host frees it
  // mid-drag.
  let mut module = HMODULE::default();
  // SAFETY: with FROM_ADDRESS the "name" is an address in this library (this function's).
  let _ = unsafe {
    GetModuleHandleExW(
      GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
      PCWSTR(start_file_drag as fn(&[PathBuf]) -> crate::Result<()> as *const u16),
      &mut module,
    )
  };
  let paths = paths.to_vec();
  let spawned = std::thread::Builder::new()
    .name("file drag".into())
    .spawn(move || {
      if let Err(error) = drag_on_this_thread(&paths) {
        log::warn!("the files couldn't be dragged out: {error}");
      }
      DRAGGING.store(false, Ordering::Release);
    });
  if let Err(error) = spawned {
    DRAGGING.store(false, Ordering::Release);
    return Err(crate::Error::Io(error));
  }
  Ok(())
}

fn drag_on_this_thread(paths: &[PathBuf]) -> windows::core::Result<()> {
  // SAFETY: balanced below; the thread is new, so it has no other apartment.
  unsafe { OleInitialize(None)? };
  let dragged = drag_paths(paths);
  // SAFETY: after every COM object of the drag is released (`drag_paths` returned).
  unsafe { OleUninitialize() };
  dragged
}

/// Drags `paths` as a shell data object, the format Explorer itself drags, until they're
/// dropped or the drag is cancelled.
fn drag_paths(paths: &[PathBuf]) -> windows::core::Result<()> {
  let mut items: Vec<*mut ITEMIDLIST> = Vec::with_capacity(paths.len());
  let mut parsed = Ok(());
  for path in paths {
    let mut item = ptr::null_mut();
    // SAFETY: `item` is a valid place for the parsed ID list, freed below.
    match unsafe { SHParseDisplayName(&HSTRING::from(path.as_os_str()), None, &mut item, 0, None) }
    {
      Ok(()) => items.push(item),
      Err(error) => {
        parsed = Err(error);
        break;
      }
    }
  }
  let dragged = parsed.and_then(|()| {
    let lists: Vec<*const ITEMIDLIST> = items.iter().map(|item| *item as *const _).collect();
    // SAFETY: the ID lists are valid until freed below, after the drag has ended.
    unsafe {
      let array: IShellItemArray = SHCreateShellItemArrayFromIDLists(&lists)?;
      let data: IDataObject = array.BindToHandler(None, &BHID_DataObject)?;
      let source: IDropSource = DropSource.into();
      let mut effect = DROPEFFECT::default();
      // DRAGDROP_S_DROP or DRAGDROP_S_CANCEL: neither is a failure to report.
      DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect).ok()
    }
  });
  for item in items {
    // SAFETY: each came from SHParseDisplayName, which allocates with the COM allocator.
    unsafe { CoTaskMemFree(Some(item as *const _)) };
  }
  dragged
}

/// The paths of the files a message from the page carries (`postMessageWithAdditionalObjects`,
/// with the `File`s of a drop): none for a message without.
pub(crate) fn message_files(
  args: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2WebMessageReceivedEventArgs,
) -> Vec<PathBuf> {
  use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2File, ICoreWebView2WebMessageReceivedEventArgs2,
  };
  use windows::core::{Interface, PWSTR};
  let Ok(args) = args.cast::<ICoreWebView2WebMessageReceivedEventArgs2>() else {
    return Vec::new();
  };
  // SAFETY: COM calls on live objects; each path string is taken (and freed) once.
  unsafe {
    let Ok(objects) = args.AdditionalObjects() else {
      return Vec::new();
    };
    let mut count = 0u32;
    if objects.Count(&mut count).is_err() {
      return Vec::new();
    }
    (0..count)
      .filter_map(|index| objects.GetValueAtIndex(index).ok())
      .filter_map(|object| object.cast::<ICoreWebView2File>().ok())
      .filter_map(|file| {
        let mut path = PWSTR::null();
        file.Path(&mut path).ok()?;
        Some(PathBuf::from(webview2_com::take_pwstr(path)))
      })
      .collect()
  }
}
