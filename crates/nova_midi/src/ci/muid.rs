//! MIDI-CI device identifiers.

/// A MIDI-CI device identifier: 28 bits, chosen at random by each device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Muid(u32);

impl Muid {
    /// Addressed to every device.
    pub const BROADCAST: Muid = Muid(0x0fff_ffff);

    /// The low 28 bits of `value`.
    pub const fn new(value: u32) -> Self {
        Self(value & 0x0fff_ffff)
    }

    /// A MUID from any random number, kept out of the reserved range
    /// (`0x0FFFFF00..=0x0FFFFFFF`, which includes [`BROADCAST`](Self::BROADCAST)).
    pub fn from_random(random: u64) -> Self {
        Self(((random ^ (random >> 32)) as u32) % 0x0fff_ff00)
    }

    /// The 28-bit number.
    pub const fn value(self) -> u32 {
        self.0
    }

    /// Whether this addresses every device ([`BROADCAST`](Self::BROADCAST)).
    pub fn is_broadcast(self) -> bool {
        self == Self::BROADCAST
    }
}
