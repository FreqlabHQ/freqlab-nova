//! The draft gain-adjustment metering extension.

use std::ptr;

use super::{activate, handle};
use crate::abi::plugin_deactivate;
use crate::abi::test_support::{Behaviour, Metered, create_initialized, extension, plugin};
use crate::clap_draft::{CLAP_EXT_GAIN_ADJUSTMENT_METERING, ClapPluginGainAdjustmentMetering};

#[test]
fn the_gain_reduction_meter_reaches_the_host_while_processing() {
    let (registration, _log) = plugin(Behaviour {
        metered: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    let get =
        extension::<ClapPluginGainAdjustmentMetering>(&instance, CLAP_EXT_GAIN_ADJUSTMENT_METERING)
            .and_then(|metering| metering.get)
            .expect("offered with a gain-reduction meter");

    // SAFETY: the instance's own plugin, alive for the test.
    let gain = || unsafe { get(handle(&instance)) };
    assert_eq!(gain(), 0.0, "inactive: no adjustment");
    assert!(activate(&instance));
    assert_eq!(gain(), Metered::GAIN_DB);
    // SAFETY: as above.
    unsafe { plugin_deactivate(handle(&instance)) };
    assert_eq!(gain(), 0.0);
}

#[test]
fn a_plugin_without_a_gain_reduction_meter_offers_no_metering() {
    let (registration, _log) = plugin(Behaviour {
        with_params: true,
        ..Behaviour::default()
    });
    let instance = create_initialized(registration, ptr::null());
    assert!(
        extension::<ClapPluginGainAdjustmentMetering>(&instance, CLAP_EXT_GAIN_ADJUSTMENT_METERING)
            .is_none()
    );
}
