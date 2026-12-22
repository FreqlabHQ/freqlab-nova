/// A parameter's indication from the host: whether a controller is mapped to it and its
/// automation state, each with an optional colour (RGBA).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParamIndication {
    /// A hardware controller is mapped to the parameter.
    pub mapped: bool,
    /// The mapping's colour, RGBA; `None` when the host gives none.
    pub mapping_color: Option<[u8; 4]>,
    /// The mapping's short label (a controller name, say).
    pub label: Option<String>,
    /// A longer description of the mapping.
    pub description: Option<String>,
    /// The parameter's automation state in the host.
    pub automation: ParamAutomation,
    /// The colour the host draws the automation in, RGBA; `None` when it gives none.
    pub automation_color: Option<[u8; 4]>,
}

/// A parameter's automation state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ParamAutomation {
    /// No automation.
    #[default]
    None,
    /// Automation exists but isn't playing.
    Present,
    /// Automation is playing back.
    Playing,
    /// The host is recording automation for the parameter.
    Recording,
    /// The user is overriding playing automation.
    Overriding,
}

/// The host tells the plugin which parameters it has mapped to a controller and which are
/// automated, so the editor can show it (CLAP param-indication).
pub trait PluginParamIndicationExtension: Send + Sync + 'static {
    /// `[main-thread]`
    fn set_mapping(
        &self,
        param_id: u32,
        mapped: bool,
        color: Option<[u8; 4]>,
        label: Option<String>,
        description: Option<String>,
    );
    /// `[main-thread]`
    fn set_automation(&self, param_id: u32, state: ParamAutomation, color: Option<[u8; 4]>);
}
