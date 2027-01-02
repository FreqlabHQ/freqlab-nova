//! The track the rack is on, as its host says, told to every plugin it hosts (CLAP
//! track-info, VST3 `IInfoListener`) and to every one it loads after.

use nova_plugin_api::TrackInfo as HostTrack;
use nova_plugin_host::TrackInfo;

use super::{Main, Shared};

/// The host's track in the plugin host's terms.
pub(super) fn from_host(track: &HostTrack) -> TrackInfo {
    let port = |channels: i32| match channels {
        1 => "mono",
        2 => "stereo",
        _ => "surround",
    };
    TrackInfo {
        name: track.name.clone(),
        color: track.color,
        channels: track
            .channel_count
            .filter(|channels| *channels > 0)
            .map(|channels| (channels, port(channels).to_owned())),
        is_return: track.is_return,
        is_bus: track.is_bus,
        is_master: track.is_master,
    }
}

impl Main {
    /// Reads the track from the host and tells the hosted plugins, now and as they load.
    pub(crate) fn track_changed(&mut self, shared: &Shared) {
        let Some(track) = shared.host_gui.track_info().as_ref().map(from_host) else {
            return;
        };
        self.template.track = Some(track.clone());
        let ids: Vec<_> = self.graph.ids().collect();
        for id in ids {
            if let Some(slot) = self.graph.slot_mut(id) {
                slot.set_track_info(Some(track.clone()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hosts_track_is_told_with_its_channels_as_a_port_type() {
        let track = HostTrack {
            name: Some("Vocals".into()),
            color: Some([200, 40, 40, 255]),
            channel_count: Some(2),
            is_bus: true,
            ..HostTrack::default()
        };
        let told = from_host(&track);
        assert_eq!(told.name.as_deref(), Some("Vocals"));
        assert_eq!(told.color, Some([200, 40, 40, 255]));
        assert_eq!(told.channels, Some((2, "stereo".to_owned())));
        assert!(told.is_bus && !told.is_return && !told.is_master);
        let mono = from_host(&HostTrack {
            channel_count: Some(1),
            ..HostTrack::default()
        });
        assert_eq!(mono.channels, Some((1, "mono".to_owned())));
        let wide = from_host(&HostTrack {
            channel_count: Some(6),
            ..HostTrack::default()
        });
        assert_eq!(wide.channels, Some((6, "surround".to_owned())));
        assert_eq!(from_host(&HostTrack::default()).channels, None);
    }
}
