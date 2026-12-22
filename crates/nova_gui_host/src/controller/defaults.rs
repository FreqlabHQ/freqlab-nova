use nova_format_runtime::PLATFORM_GUI_API;
use nova_plugin_api::GuiConfig;

pub(super) fn default_gui_configuration() -> GuiConfig {
    GuiConfig {
        api: PLATFORM_GUI_API,
        is_floating: false,
    }
}
