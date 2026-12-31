// [Freqlab Nova] Dragging files out of the webview to other apps (a rendered sample onto a
// DAW's track), as the page asks while the mouse button is down. The files go as a shell data
// object, the format Explorer itself drags.

use std::{path::PathBuf, ptr};

use windows::{
  core::{implement, BOOL, HRESULT, HSTRING},
  Win32::{
    Foundation::{DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, S_OK},
    System::{
      Com::{CoTaskMemFree, IDataObject},
      Ole::{DoDragDrop, IDropSource, IDropSource_Impl, DROPEFFECT, DROPEFFECT_COPY},
      SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
    },
    UI::Shell::{
      BHID_DataObject, Common::ITEMIDLIST, IShellItemArray, SHCreateShellItemArrayFromIDLists,
      SHParseDisplayName,
    },
  },
};

/// Drops when the left button is let go, cancels on Escape.
#[implement(IDropSource)]
struct DropSource;

#[allow(non_snake_case)]
impl IDropSource_Impl for DropSource_Impl {
  fn QueryContinueDrag(&self, escape_pressed: BOOL, key_state: MODIFIERKEYS_FLAGS) -> HRESULT {
    if escape_pressed.as_bool() {
      DRAGDROP_S_CANCEL
    } else if key_state.0 & MK_LBUTTON.0 == 0 {
      DRAGDROP_S_DROP
    } else {
      S_OK
    }
  }

  fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
    DRAGDROP_S_USEDEFAULTCURSORS
  }
}

/// Drags `paths` until they're dropped or the drag is cancelled (OLE's modal loop on this, the
/// UI, thread).
pub(crate) fn start_file_drag(paths: &[PathBuf]) -> crate::Result<()> {
  let mut items: Vec<*mut ITEMIDLIST> = Vec::with_capacity(paths.len());
  let mut parsed = Ok(());
  for path in paths {
    let mut item = ptr::null_mut();
    // SAFETY: `item` is a valid place for the parsed ID list, freed below.
    match unsafe { SHParseDisplayName(&HSTRING::from(path.as_os_str()), None, &mut item, 0, None) } {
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
      let _ = DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect);
    }
    Ok(())
  });
  for item in items {
    // SAFETY: each came from SHParseDisplayName, which allocates with the COM allocator.
    unsafe { CoTaskMemFree(Some(item as *const _)) };
  }
  dragged.map_err(Into::into)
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
