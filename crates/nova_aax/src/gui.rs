//! The GUI (`AAX_IACFEffectGUI` and `_V2`, and the SDK's scale-factor version when it has
//! one): the plug-in's editor in the view container's native view, its size and scale,
//! resizing from the plug-in, and the host's handling of clicks on parameter controls and
//! control highlights.
//!
//! The GUI finds its instance through the data model the controller hands back.
//!
//! Its methods are installed in [`VTBL`] and only called through it, so `this` is a live
//! GUI and the host passes every other pointer as the interface defines it: null, or
//! valid for the call. The `SAFETY` comments call this the vtable contract.

use std::ffi::c_void;
use std::sync::Arc;

use nova_format_runtime::attach_editor;
use nova_plugin_api::{GuiSize, HostWindow, PluginGuiExtension};
use parking_lot::Mutex;

use crate::com::{
    ComClass, ComObject, add_ref, guard_result, query, query_interface, release, same_iid,
    write_out,
};
use crate::data_model::DataModel;
use crate::host::ViewContainer;
use crate::instance::Instance;
use crate::sys::*;

/// What the plug-in's resize requests and control clicks reach: the open view.
pub(crate) struct ViewShared {
    gui: Arc<dyn PluginGuiExtension>,
    container: ViewContainer,
}

impl ViewShared {
    /// The plug-in asks for a new size. `[main-thread]`
    pub(crate) fn request_resize(&self, size: GuiSize) -> bool {
        let resized = self
            .container
            .set_size(size.width as f32, size.height as f32);
        if resized && let Err(error) = self.gui.main_thread().set_size(size) {
            log::debug!("aax: the editor kept its size: {error}");
        }
        resized
    }

    /// The host's scale factor for the view: the editor takes it, and the host's window
    /// follows the size the editor then has. `[main-thread]`
    pub(crate) fn set_scale(&self, scale: f64) {
        if let Err(error) = self.gui.main_thread().set_scale(scale) {
            log::debug!("aax: the editor kept its scale: {error}");
            return;
        }
        if let Ok(size) = self.gui.query().get_size()
            && !self
                .container
                .set_size(size.width as f32, size.height as f32)
        {
            log::debug!("aax: the host refused the scaled size");
        }
    }

    /// A click on a parameter's control, offered to the host first: Pro Tools takes
    /// modifier-clicks (automation menus, defaults, control-surface assignment). True when
    /// it handled the click.
    pub(crate) fn parameter_click(&self, aax_id: &str, secondary: bool) -> bool {
        let modifiers = click_modifiers(self.container.modifiers(), secondary);
        let handled = self.container.parameter_mouse_down(aax_id, modifiers);
        self.container.parameter_mouse_up(aax_id, modifiers);
        handled
    }
}

/// The modifiers of a click for the host: the keys it reports held, and the secondary
/// button, which only the plug-in's editor saw.
fn click_modifiers(held: u32, secondary: bool) -> u32 {
    if secondary {
        held | SECONDARY_BUTTON
    } else {
        held
    }
}

#[allow(
    clippy::unnecessary_cast,
    reason = "the SDK's enums are `i32` under MSVC and `u32` elsewhere"
)]
const SECONDARY_BUTTON: u32 = AAX_eModifiers_SecondaryButton as u32;

pub(crate) struct Gui {
    /// The instance of the data model the controller handed back, while initialised.
    instance: Mutex<Option<Arc<Instance>>>,
    /// The scale factor the host gave last, for a view it attaches later.
    scale: Mutex<Option<f64>>,
}

impl Gui {
    pub(crate) fn new() -> Self {
        Self {
            instance: Mutex::new(None),
            scale: Mutex::new(None),
        }
    }

    /// The instance and its editor, while the core lives.
    fn editor(&self) -> Option<(Arc<Instance>, Arc<dyn PluginGuiExtension>)> {
        let instance = self.instance.lock().clone()?;
        let gui = instance.editor()?;
        Some((instance, gui))
    }

    fn close(&self) {
        let instance = self.instance.lock().clone();
        if let Some(instance) = instance {
            instance.close_editor();
        }
    }
}

impl Drop for Gui {
    fn drop(&mut self) {
        self.close();
    }
}

/// The newest GUI interface this build answers: the SDK's scale-factor version when the
/// bindings have it (`cfg(nova_aax_gui_scaling)`, SDK 2.10), else `_V2`.
#[cfg(not(nova_aax_gui_scaling))]
type GuiVtbl = AAX_IACFEffectGUI_V2Vtbl;
#[cfg(nova_aax_gui_scaling)]
type GuiVtbl = NovaScalingGuiVtbl;

impl ComClass for Gui {
    type Vtbl = GuiVtbl;

    fn vtbl() -> &'static Self::Vtbl {
        &VTBL
    }

    fn implements(iid: &acfIID) -> bool {
        #[cfg(nova_aax_gui_scaling)]
        if same_iid(iid, &NOVA_SCALING_GUI_IID) {
            return true;
        }
        same_iid(iid, &IID_IAAXEffectGUIV1) || same_iid(iid, &IID_IAAXEffectGUIV2)
    }
}

/// # Safety
///
/// `this` is the interface pointer of a live GUI: the `this` a method of [`VTBL`] was
/// called with, since only GUIs carry that vtable.
unsafe fn gui<'a>(this: *mut c_void) -> &'a Gui {
    // SAFETY: the caller's guarantee.
    unsafe { ComObject::<Gui>::data(this) }
}

unsafe extern "system" fn initialize(
    this: *mut c_void,
    controller: *mut IACFUnknown,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs): `controller` is null or the host's
    // live controller.
    unsafe {
        guard_result("aax GUI Initialize", || {
            // The controller answers for the instance's data model.
            let model = query::<AAX_IACFEffectParametersVtbl>(controller.cast());
            let instance = model.as_ref().and_then(|model| {
                ComObject::<DataModel>::downcast(model.as_ptr()).and_then(DataModel::instance)
            });
            let Some(instance) = instance else {
                return AAX_ERROR_NOT_INITIALIZED;
            };
            *gui(this).instance.lock() = Some(instance);
            AAX_SUCCESS
        })
    }
}

unsafe extern "system" fn uninitialize(this: *mut c_void) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        guard_result("aax GUI Uninitialize", || {
            let gui = gui(this);
            gui.close();
            *gui.instance.lock() = None;
            AAX_SUCCESS
        })
    }
}

unsafe extern "system" fn notification_received(
    _this: *mut c_void,
    _kind: AAX_CTypeID,
    _data: *const c_void,
    _size: u32,
) -> AAX_Result {
    AAX_SUCCESS
}

unsafe extern "system" fn set_view_container(
    this: *mut c_void,
    container: *mut IACFUnknown,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs): `container` is null or the host's live
    // view container.
    unsafe {
        guard_result("aax SetViewContainer", || {
            let this_gui = gui(this);
            // A null container detaches; a new one replaces the one before it, which
            // the editor leaves first. An editor that was only created for its size
            // stays.
            let instance = this_gui.instance.lock().clone();
            let attached = instance
                .as_ref()
                .is_some_and(|instance| instance.gui_view().is_some());
            if container.is_null() || attached {
                this_gui.close();
            }
            if container.is_null() {
                return AAX_SUCCESS;
            }
            let Some((instance, editor)) = this_gui.editor() else {
                return AAX_ERROR_NOT_INITIALIZED;
            };
            let Some(container) = ViewContainer::new(container.cast()) else {
                return AAX_ERROR_NULL_OBJECT;
            };
            let parent = container.native_view();
            let window = match container.kind() as u32 {
                AAX_eViewContainer_Type_NSView => HostWindow::cocoa(parent),
                AAX_eViewContainer_Type_HWND => HostWindow::win32(parent),
                _ => None,
            };
            let Some(window) = window else {
                return AAX_ERROR_INVALID_ARGUMENT;
            };
            if !instance.ensure_editor(editor.as_ref()) {
                return AAX_ERROR_NULL_OBJECT;
            }
            let attached = attach_editor("aax", editor.as_ref(), window, |query| {
                query.get_size().ok()
            });
            if attached.is_err() {
                return AAX_ERROR_NULL_OBJECT;
            }
            let view = Arc::new(ViewShared {
                gui: editor,
                container,
            });
            // A scale the host gave before there was a view to take it.
            if let Some(scale) = *this_gui.scale.lock() {
                view.set_scale(scale);
            }
            instance.attach_view(view);
            AAX_SUCCESS
        })
    }
}

/// # Safety
///
/// `out` is null or valid for writing a point.
unsafe fn write_point(out: *mut AAX_Point, size: GuiSize) -> AAX_Result {
    // SAFETY: the caller's guarantee.
    unsafe {
        write_out(
            out,
            AAX_Point {
                vert: size.height as f32,
                horz: size.width as f32,
            },
        )
    }
}

unsafe extern "system" fn get_view_size(this: *mut c_void, out: *mut AAX_Point) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        guard_result("aax GetViewSize", || {
            let this_gui = gui(this);
            let Some((instance, editor)) = this_gui.editor() else {
                return AAX_ERROR_NOT_INITIALIZED;
            };
            let size = crate::quirks::size_before_attach(
                || instance.ensure_editor(editor.as_ref()),
                || editor.query().get_size().ok(),
            );
            match size {
                Some(size) => write_point(out, size),
                None => AAX_ERROR_INVALID_VIEW_SIZE,
            }
        })
    }
}

unsafe extern "system" fn get_minimum_view_size(
    this: *mut c_void,
    out: *mut AAX_Point,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        guard_result("aax GetMinimumViewSize", || {
            let Some((_, editor)) = gui(this).editor() else {
                return AAX_ERROR_NOT_INITIALIZED;
            };
            // The smallest size the editor adjusts a tiny one to is its minimum.
            match editor.query().adjust_size(GuiSize {
                width: 1,
                height: 1,
            }) {
                Ok(size) => write_point(out, size),
                Err(_) => AAX_ERROR_UNIMPLEMENTED,
            }
        })
    }
}

unsafe extern "system" fn draw(_this: *mut c_void, _rect: *mut AAX_Rect) -> AAX_Result {
    // The editor draws itself.
    AAX_SUCCESS
}

unsafe extern "system" fn timer_wakeup(_this: *mut c_void) -> AAX_Result {
    AAX_SUCCESS
}

unsafe extern "system" fn parameter_updated(_this: *mut c_void, _id: AAX_CParamID) -> AAX_Result {
    // The editor follows the plug-in's parameters itself.
    AAX_SUCCESS
}

unsafe extern "system" fn get_custom_label(
    _this: *mut c_void,
    _selector: AAX_EPlugInStrings,
    _out: *mut AAX_IString,
) -> AAX_Result {
    AAX_ERROR_NULL_OBJECT
}

unsafe extern "system" fn set_control_highlight_info(
    this: *mut c_void,
    id: AAX_CParamID,
    highlighted: AAX_CBoolean,
    color: AAX_EHighlightColor,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        guard_result("aax SetControlHighlightInfo", || {
            let Some((instance, _)) = gui(this).editor() else {
                return AAX_ERROR_NOT_INITIALIZED;
            };
            let core_id = match instance.params.by_host_id(id) {
                Ok(param) => param.core_id,
                Err(error) => return error,
            };
            let Some(core_id) = core_id else {
                return AAX_ERROR_INVALID_PARAMETER_ID;
            };
            // Pro Tools highlights the controls a control surface is on, in the surface's
            // colour: the plug-in shows it as a mapping.
            if let Some(indication) = &instance.caps.param_indication {
                let rgba = match color {
                    AAX_eHighlightColor_Red => [0xE0, 0x30, 0x30, 0xFF],
                    AAX_eHighlightColor_Blue => [0x30, 0x60, 0xE0, 0xFF],
                    AAX_eHighlightColor_Green => [0x30, 0xC0, 0x50, 0xFF],
                    _ => [0xE0, 0xC0, 0x30, 0xFF],
                };
                indication.set_mapping(core_id, highlighted != 0, Some(rgba), None, None);
            }
            AAX_SUCCESS
        })
    }
}

/// `UpdateScalingFactor` (SDK 2.10): Pro Tools 2026.11's per-monitor scale for the
/// view on Windows. The editor takes it now if it is open, or when it is attached.
#[cfg(nova_aax_gui_scaling)]
unsafe extern "system" fn update_scaling_factor(
    this: *mut c_void,
    _container: *mut IACFUnknown,
    scale: f32,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        guard_result("aax UpdateScalingFactor", || {
            if !scale.is_finite() || scale <= 0.0 {
                return AAX_ERROR_INVALID_ARGUMENT;
            }
            let this_gui = gui(this);
            let scale = f64::from(scale);
            *this_gui.scale.lock() = Some(scale);
            let view = this_gui
                .instance
                .lock()
                .clone()
                .and_then(|instance| instance.gui_view());
            if let Some(view) = view {
                view.set_scale(scale);
            }
            AAX_SUCCESS
        })
    }
}

/// The vtable, with the methods of the newest interface on top of `_V2`'s.
macro_rules! gui_vtbl {
    ($($newer:tt)*) => {
        static VTBL: GuiVtbl = GuiVtbl {
            $($newer)*
            AddRef: add_ref::<Gui>,
            Draw: draw,
            GetCustomLabel: get_custom_label,
            GetMinimumViewSize: get_minimum_view_size,
            GetViewSize: get_view_size,
            Initialize: initialize,
            NotificationReceived: notification_received,
            ParameterUpdated: parameter_updated,
            QueryInterface: query_interface::<Gui>,
            Release: release::<Gui>,
            SetControlHighlightInfo: set_control_highlight_info,
            SetViewContainer: set_view_container,
            TimerWakeup: timer_wakeup,
            Uninitialize: uninitialize,
        };
    };
}

#[cfg(not(nova_aax_gui_scaling))]
gui_vtbl!();
#[cfg(nova_aax_gui_scaling)]
gui_vtbl!(UpdateScalingFactor: update_scaling_factor,);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secondary_click_adds_its_button_to_the_keys_held() {
        let held = 0b101;
        assert_eq!(SECONDARY_BUTTON & held, 0, "a bit of its own");
        assert_eq!(click_modifiers(held, false), held);
        assert_eq!(click_modifiers(held, true), held | SECONDARY_BUTTON);
        assert_eq!(click_modifiers(0, true), SECONDARY_BUTTON);
    }
}
