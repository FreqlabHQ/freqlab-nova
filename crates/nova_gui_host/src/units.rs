use dpi::LogicalSize;
use nova_plugin_api::{GuiSize, GuiSizeUnit};

/// Conversion between the host's GUI sizes and logical sizes.
///
/// Most hosts give editor sizes in physical pixels (CLAP and VST3 on Windows and Linux),
/// others in logical points (macOS, some wrappers); the format backend says which
/// ([`GuiSizeUnit`]). Editors lay out in logical points.
#[derive(Debug, Clone, Copy)]
pub struct DpiConverter {
    scale_factor: f64,
    host_size_unit: GuiSizeUnit,
}

/// A [`GuiSizeUnit`] stored in an atomic.
pub(crate) fn size_unit_to_u8(unit: GuiSizeUnit) -> u8 {
    match unit {
        GuiSizeUnit::PhysicalPixels => 0,
        GuiSizeUnit::LogicalPoints => 1,
    }
}

pub(crate) fn size_unit_from_u8(value: u8) -> GuiSizeUnit {
    match value {
        1 => GuiSizeUnit::LogicalPoints,
        _ => GuiSizeUnit::PhysicalPixels,
    }
}

impl DpiConverter {
    #[cfg(test)]
    pub(crate) fn new(scale_factor: f64) -> Self {
        Self::with_host_size_unit(scale_factor, GuiSizeUnit::PhysicalPixels)
    }

    /// A converter for a host that counts in `host_size_unit`, at `scale_factor` physical
    /// pixels per logical point (1 for an unusable factor).
    pub fn with_host_size_unit(scale_factor: f64, host_size_unit: GuiSizeUnit) -> Self {
        Self {
            scale_factor: if is_usable_scale(scale_factor) {
                scale_factor
            } else {
                1.0
            },
            host_size_unit,
        }
    }

    /// Physical pixels per logical point.
    pub fn scale(&self) -> f64 {
        self.scale_factor
    }

    /// Takes a new scale factor. A zero, negative, or non-finite factor (a host bug) is
    /// ignored: dividing by it would give infinite or NaN bounds.
    pub fn set_scale(&mut self, scale_factor: f64) {
        if is_usable_scale(scale_factor) {
            self.scale_factor = scale_factor;
        } else {
            log::warn!("gui dpi: ignoring unusable scale factor {scale_factor}");
        }
    }

    /// Converts a host [`GuiSize`] into a logical size for internal layout.
    pub fn gui_size_to_logical(&self, size: GuiSize) -> LogicalSize<f64> {
        match self.host_size_unit {
            GuiSizeUnit::PhysicalPixels => LogicalSize::new(
                size.width as f64 / self.scale_factor,
                size.height as f64 / self.scale_factor,
            ),
            GuiSizeUnit::LogicalPoints => LogicalSize::new(size.width as f64, size.height as f64),
        }
    }

    /// Converts a logical size back into the host's GUI size unit.
    pub fn logical_size_to_gui(&self, size: LogicalSize<f64>) -> GuiSize {
        match self.host_size_unit {
            GuiSizeUnit::PhysicalPixels => GuiSize {
                width: (size.width * self.scale_factor).round() as u32,
                height: (size.height * self.scale_factor).round() as u32,
            },
            GuiSizeUnit::LogicalPoints => GuiSize {
                width: size.width.round() as u32,
                height: size.height.round() as u32,
            },
        }
    }
}

fn is_usable_scale(scale_factor: f64) -> bool {
    scale_factor.is_finite() && scale_factor > 0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_unusable_scale_factors() {
        let mut dpi = DpiConverter::new(0.0);
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            dpi.set_scale(bad);
        }
        let logical = dpi.gui_size_to_logical(GuiSize {
            width: 300,
            height: 200,
        });
        assert_eq!((logical.width, logical.height), (300.0, 200.0));

        dpi.set_scale(2.0);
        dpi.set_scale(f64::NAN);
        let logical = dpi.gui_size_to_logical(GuiSize {
            width: 300,
            height: 200,
        });
        assert_eq!((logical.width, logical.height), (150.0, 100.0));
    }

    #[test]
    fn converts_host_physical_size_to_logical_size() {
        let dpi = DpiConverter::new(1.5);
        let logical = dpi.gui_size_to_logical(GuiSize {
            width: 900,
            height: 600,
        });

        assert_eq!(logical.width, 600.0);
        assert_eq!(logical.height, 400.0);
    }

    #[test]
    fn converts_logical_size_to_host_physical_size() {
        let dpi = DpiConverter::new(1.5);
        let physical = dpi.logical_size_to_gui(LogicalSize::new(600.0, 400.0));

        assert_eq!(physical.width, 900);
        assert_eq!(physical.height, 600);
    }

    #[test]
    fn keeps_luna_style_logical_host_size_unscaled() {
        let dpi = DpiConverter::with_host_size_unit(2.0, GuiSizeUnit::LogicalPoints);
        let logical = dpi.gui_size_to_logical(GuiSize {
            width: 320,
            height: 380,
        });

        assert_eq!(logical.width, 320.0);
        assert_eq!(logical.height, 380.0);

        let host = dpi.logical_size_to_gui(LogicalSize::new(320.0, 380.0));
        assert_eq!(host.width, 320);
        assert_eq!(host.height, 380);
    }
}
