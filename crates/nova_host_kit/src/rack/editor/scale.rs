//! The display scale a hosted editor is told: the host's, when it gives the rack's editor
//! one, else the scale of the display the rack's window is on, and again whenever that
//! changes (the window moved to another display, the display's setting changed). macOS
//! editors work in points and read their window's backing scale, so the plugin wrapper
//! passes nothing there.

/// A usable scale: finite and above zero.
fn valid(scale: f64) -> Option<f64> {
    (scale.is_finite() && scale > 0.0).then_some(scale)
}

/// The scale last told to the hosted editor.
#[derive(Debug, Default)]
pub(crate) struct EditorScale {
    told: Option<f64>,
}

impl EditorScale {
    /// The scale to tell the open editor, the host's (`host`) else the window's
    /// (`window`), when the editor doesn't know it already.
    pub(crate) fn changed(&mut self, host: Option<f64>, window: Option<f64>) -> Option<f64> {
        let wanted = host.and_then(valid).or_else(|| window.and_then(valid))?;
        if self.told == Some(wanted) {
            return None;
        }
        self.told = Some(wanted);
        Some(wanted)
    }

    /// Another editor opened: it is told the scale afresh.
    pub(crate) fn editor_opened(&mut self) {
        self.told = None;
    }
}

/// The scale an X11 desktop asks for: its `Xft.dpi` resource over the standard 96 dpi.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn xft_scale(resources: &str) -> Option<f64> {
    resources
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim() == "Xft.dpi")
        .and_then(|(_, dpi)| dpi.trim().parse::<f64>().ok())
        .and_then(|dpi| valid(dpi / 96.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hosts_scale_comes_first_and_each_change_is_told_once() {
        let mut scale = EditorScale::default();
        assert_eq!(scale.changed(None, None), None);
        assert_eq!(scale.changed(None, Some(1.5)), Some(1.5));
        assert_eq!(scale.changed(None, Some(1.5)), None, "told already");
        // The window moved to another display.
        assert_eq!(scale.changed(None, Some(2.0)), Some(2.0));
        // The host's scale overrides the window's.
        assert_eq!(scale.changed(Some(1.25), Some(2.0)), Some(1.25));
        assert_eq!(scale.changed(Some(f64::NAN), Some(2.0)), Some(2.0));
        assert_eq!(scale.changed(Some(0.0), Some(2.0)), None);
        // A new editor is told again.
        scale.editor_opened();
        assert_eq!(scale.changed(None, Some(2.0)), Some(2.0));
    }

    #[test]
    fn an_x11_desktops_scale_is_its_xft_dpi_over_96() {
        assert_eq!(
            xft_scale("Xft.antialias:\t1\nXft.dpi:\t192\nXft.hinting:\t1\n"),
            Some(2.0)
        );
        assert_eq!(xft_scale("Xft.dpi: 144"), Some(1.5));
        assert_eq!(xft_scale("Xft.hinting:\t1"), None);
        assert_eq!(xft_scale("Xft.dpi:\tlots"), None);
        assert_eq!(xft_scale("Xft.dpi:\t0"), None);
    }
}
