//! The bounds every hosted plugin is held to at activation, whatever its format and
//! whichever process it runs in. A plugin's answers size the host's buffers and the
//! graph's delay lines, so each activation path (CLAP, VST3, Audio Unit, and the reply of
//! a helper process, which may be compromised) checks them here before allocating. The
//! format the host application asks for is bounded here too, for the same reason.

use crate::{HostError, Misbehavior};

/// Audio or note ports per side beyond which a plugin is refused: far more than any real
/// plugin has, and few enough that a garbage count can't make the host allocate gigabytes.
pub const MAX_PORTS: u32 = 256;
/// Channels per audio port beyond which a plugin is refused (7th-order ambisonics is 64).
pub const MAX_PORT_CHANNELS: u32 = 256;
/// Channels on one side, over all its ports, beyond which a plugin is refused: the
/// processor keeps a buffer of the largest block for each.
pub const MAX_CHANNELS: u32 = 1024;
/// The longest latency a plugin may report; more is refused at activation, since the
/// graph would allocate delay lines that long for every path around it.
pub const MAX_LATENCY_SECONDS: f64 = nova_graph::DEFAULT_MAX_LATENCY_SECONDS;
/// The longest block a plugin can be activated for: every channel gets a buffer this
/// long, in the processor and in a helper process's shared memory.
pub const MAX_BLOCK: u32 = 1 << 20;
/// The highest sample rate a plugin can be activated at (DXD is 352.8 kHz, the fastest
/// converters 768 kHz). It also bounds [`MAX_LATENCY_SECONDS`] in samples.
pub const MAX_SAMPLE_RATE: f64 = 3_072_000.0;

/// The format a host asks a plugin to activate for.
pub(crate) fn check_format(sample_rate: f64, max_block: u32) -> Result<(), HostError> {
    let rate = sample_rate.is_finite() && sample_rate > 0.0 && sample_rate <= MAX_SAMPLE_RATE;
    if rate && (1..=MAX_BLOCK).contains(&max_block) {
        Ok(())
    } else {
        Err(HostError::InvalidArgument(format!(
            "can't activate at {sample_rate} Hz with blocks up to {max_block}"
        )))
    }
}

/// How many ports (buses, elements) a plugin reports on one side, before any is read.
pub(crate) fn check_port_count(input: bool, count: u32) -> Result<u32, HostError> {
    if count > MAX_PORTS {
        return Err(HostError::Misbehaved(Misbehavior::TooManyPorts {
            input,
            count,
        }));
    }
    Ok(count)
}

/// The channels of every port on one side.
pub(crate) fn check_ports(input: bool, channels: &[u32]) -> Result<(), HostError> {
    check_port_count(input, channels.len().try_into().unwrap_or(u32::MAX))?;
    for (port, &channels) in channels.iter().enumerate() {
        if channels > MAX_PORT_CHANNELS {
            return Err(HostError::Misbehaved(Misbehavior::TooManyChannels {
                input,
                port: port as u32,
                channels,
            }));
        }
    }
    check_channels(input, channels.iter().map(|&c| u64::from(c)).sum())
}

/// The channels of one side over all its ports (all a helper process's reply gives).
pub(crate) fn check_channels(input: bool, channels: u64) -> Result<(), HostError> {
    if channels > u64::from(MAX_CHANNELS) {
        return Err(HostError::Misbehaved(Misbehavior::TooManyChannelsInAll {
            input,
            channels: channels.try_into().unwrap_or(u32::MAX),
        }));
    }
    Ok(())
}

/// A latency in samples at `sample_rate`.
pub(crate) fn check_latency(samples: u32, sample_rate: f64) -> Result<u32, HostError> {
    if f64::from(samples) > MAX_LATENCY_SECONDS * sample_rate {
        return Err(HostError::Misbehaved(Misbehavior::Latency { samples }));
    }
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(result: Result<impl std::fmt::Debug, HostError>) -> Misbehavior {
        match result {
            Err(HostError::Misbehaved(why)) => why,
            other => panic!("not refused: {other:?}"),
        }
    }

    #[test]
    fn real_layouts_pass_and_garbage_is_refused_before_anything_is_allocated() {
        assert_eq!(check_ports(true, &[]), Ok(()));
        assert_eq!(check_ports(false, &[2, 2, 64]), Ok(()));
        assert_eq!(check_ports(true, &[MAX_PORT_CHANNELS; 4]), Ok(()));
        assert_eq!(
            refused(check_port_count(true, u32::MAX)),
            Misbehavior::TooManyPorts {
                input: true,
                count: u32::MAX
            }
        );
        assert_eq!(
            refused(check_ports(false, &[2, u32::MAX])),
            Misbehavior::TooManyChannels {
                input: false,
                port: 1,
                channels: u32::MAX
            }
        );
        // Each port within its limit, too many together.
        assert_eq!(
            refused(check_ports(true, &[MAX_PORT_CHANNELS; 5])),
            Misbehavior::TooManyChannelsInAll {
                input: true,
                channels: 5 * MAX_PORT_CHANNELS
            }
        );
        assert!(matches!(
            refused(check_channels(false, u64::MAX)),
            Misbehavior::TooManyChannelsInAll { input: false, .. }
        ));
    }

    #[test]
    fn a_latency_is_bounded_in_seconds_at_the_activation_rate() {
        assert_eq!(check_latency(0, 48_000.0).unwrap(), 0);
        assert_eq!(check_latency(48_000 * 60, 48_000.0).unwrap(), 48_000 * 60);
        assert_eq!(
            refused(check_latency(48_000 * 60 + 1, 48_000.0)),
            Misbehavior::Latency {
                samples: 48_000 * 60 + 1
            }
        );
        assert_eq!(
            refused(check_latency(u32::MAX, 192_000.0)),
            Misbehavior::Latency { samples: u32::MAX }
        );
    }

    #[test]
    fn a_format_needs_a_real_rate_and_block_within_the_limits() {
        assert_eq!(check_format(44_100.0, 1), Ok(()));
        assert_eq!(check_format(MAX_SAMPLE_RATE, MAX_BLOCK), Ok(()));
        for (rate, block) in [
            (0.0, 64),
            (-1.0, 64),
            (f64::NAN, 64),
            (f64::INFINITY, 64),
            (48_000.0, 0),
            (48_000.0, MAX_BLOCK + 1),
            (48_000.0, u32::MAX),
            (MAX_SAMPLE_RATE * 2.0, 64),
            (f64::MAX, 64),
        ] {
            assert_eq!(
                check_format(rate, block),
                Err(HostError::InvalidArgument(format!(
                    "can't activate at {rate} Hz with blocks up to {block}"
                ))),
                "{rate} {block}"
            );
        }
    }
}
