use super::buses::{arrangement_for, layout_of};
use super::*;
use crate::{PortLayout, PortRequest};

#[test]
fn restart_flags_about_parameters_become_rescan_flags() {
    assert_eq!(
        param_rescan(RESTART_PARAM_VALUES_CHANGED),
        CLAP_PARAM_RESCAN_VALUES
    );
    assert_eq!(
        param_rescan(RESTART_PARAM_TITLES_CHANGED),
        CLAP_PARAM_RESCAN_INFO
    );
    assert_eq!(
        param_rescan(RESTART_PARAM_VALUES_CHANGED | RESTART_PARAM_TITLES_CHANGED),
        CLAP_PARAM_RESCAN_VALUES | CLAP_PARAM_RESCAN_INFO
    );
    // Flags that are other requests aren't passed on as rescan bits.
    assert_eq!(
        param_rescan(RESTART_LATENCY_CHANGED | RESTART_IO_CHANGED),
        0
    );
}

#[test]
fn class_ids_round_trip_through_hex() {
    let info = Vst3ClassInfo {
        cid: [0xAB; 16],
        name: String::new(),
        vendor: String::new(),
        version: String::new(),
        subcategories: vec!["Fx".into()],
        sdk_version: String::new(),
    };
    assert_eq!(info.id(), "AB".repeat(16));
    assert_eq!(parse_cid(&info.id()), Some(info.cid));
    assert_eq!(parse_cid("xyz"), None);
    assert!(!info.is_instrument());
}

fn request(channels: u32, layout: PortLayout) -> PortRequest {
    PortRequest {
        is_input: false,
        port_index: 0,
        channels,
        layout,
    }
}

const SEVEN_ONE_FOUR: [u8; 12] = [0, 1, 2, 3, 4, 5, 9, 10, 12, 14, 15, 17];

#[test]
fn port_layouts_become_speaker_arrangements_and_back() {
    let five_one = PortLayout::Surround(vec![0, 1, 2, 3, 4, 5]);
    let seven_one_four = PortLayout::Surround(SEVEN_ONE_FOUR.to_vec());
    let ambix = PortLayout::ambisonic(nova_speakers::AmbisonicConfig::ACN_SN3D);
    // `k51`, `k71_4`, `kAmbi3rdOrderACN`, `kMono`, `kStereo`.
    let cases = [
        (request(6, five_one.clone()), 0x3f),
        (request(12, seven_one_four), 0x2_d63f),
        (request(16, ambix), 0x3_ffc0_00f0_0000),
        (request(1, PortLayout::Mono), 1 << 19),
        (request(2, PortLayout::Stereo), 0b11),
    ];
    for (request, arrangement) in cases {
        assert_eq!(arrangement_for(&request), Ok(arrangement), "{request:?}");
        assert_eq!(layout_of(arrangement), request.layout);
    }
    // A count alone takes the usual arrangement, which VST3 reads back as speakers.
    let six = arrangement_for(&request(6, PortLayout::Channels)).unwrap();
    assert_eq!(layout_of(six), five_one);
    // ACN speakers past order 7, and speakers with no position, are just channels.
    assert_eq!(layout_of(1 << 63), PortLayout::Channels);
}

#[test]
fn layouts_vst3_cant_express_are_refused() {
    let refused = |request: PortRequest| {
        assert!(
            matches!(
                arrangement_for(&request),
                Err(HostError::InvalidArgument(_))
            ),
            "{request:?}"
        );
    };
    // Logic's 7.1 order (side pair before rear pair) isn't VST3's speaker order.
    refused(request(
        8,
        PortLayout::Surround(vec![0, 1, 2, 3, 9, 10, 4, 5]),
    ));
    refused(request(2, PortLayout::Surround(vec![1, 0])));
    // FuMa, N3D and order 0 have no VST3 arrangement.
    refused(request(
        4,
        PortLayout::Ambisonic {
            ordering: clap_sys::ext::ambisonic::CLAP_AMBISONIC_ORDERING_FUMA,
            normalization: clap_sys::ext::ambisonic::CLAP_AMBISONIC_NORMALIZATION_MAXN,
        },
    ));
    refused(request(
        4,
        PortLayout::Ambisonic {
            ordering: clap_sys::ext::ambisonic::CLAP_AMBISONIC_ORDERING_ACN,
            normalization: clap_sys::ext::ambisonic::CLAP_AMBISONIC_NORMALIZATION_N3D,
        },
    ));
    refused(request(
        1,
        PortLayout::ambisonic(nova_speakers::AmbisonicConfig::ACN_SN3D),
    ));
    refused(request(65, PortLayout::Channels));
}

#[test]
fn the_song_position_in_samples_comes_from_the_hosts_position() {
    use super::processor::project_samples;
    let at = |seconds| Transport {
        position_seconds: Some(seconds),
        ..Transport::default()
    };
    assert_eq!(project_samples(&at(2.0), 48_000.0, 0), Some(96_000));
    assert_eq!(
        project_samples(&at(2.0), 48_000.0, 64),
        Some(96_064),
        "a later piece"
    );
    assert_eq!(
        project_samples(&at(-0.5), 48_000.0, 0),
        Some(-24_000),
        "a pre-roll"
    );
    assert_eq!(project_samples(&Transport::default(), 48_000.0, 0), None);
    assert_eq!(project_samples(&at(f64::NAN), 48_000.0, 0), None);
}
