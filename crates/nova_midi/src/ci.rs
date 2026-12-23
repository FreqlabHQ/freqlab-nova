//! MIDI-CI (Capability Inquiry, MIDI 2.0's SysEx protocol): discovery, MUIDs, ACK/NAK,
//! profiles, property exchange, process inquiry and endpoint messages, parsed without
//! allocating and encoded as complete SysEx messages (`F0 7E … F7`).
//!
//! A plugin runs two sides: a [`Responder`] that answers discovery, profiles, property
//! exchange, process inquiry (MIDI message reports from a [`crate::state::MidiState`]) and
//! endpoint inquiries, and an [`Initiator`] that discovers other devices and asks them for
//! profiles, properties (get, set, subscribe) and their MIDI state. A plugin that runs
//! both under one MUID feeds them through [`handle_both`].
//!
//! Layouts follow the MIDI-CI 1.2 specification (message version 2); version 1 messages
//! parse too (their missing fields read as zero), and later versions parse with their
//! extra trailing fields ignored. Multi-byte numbers are 7-bit little-endian: 14 bits in
//! two bytes, 28 bits in four.

/// Where a message is aimed: one channel, the whole group, or the whole function block
/// (the SysEx "device ID" byte).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Address {
    /// One MIDI channel, 0..=15.
    Channel(u8),
    /// Every channel of the group the message travels in (device ID 0x7E).
    Group,
    /// The whole function block (device ID 0x7F).
    FunctionBlock,
}

impl Address {
    fn byte(self) -> u8 {
        match self {
            Address::Channel(channel) => channel & 0x0f,
            Address::Group => 0x7e,
            Address::FunctionBlock => 0x7f,
        }
    }

    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0x00..=0x0f => Some(Address::Channel(byte)),
            0x7e => Some(Address::Group),
            0x7f => Some(Address::FunctionBlock),
            _ => None,
        }
    }
}

/// The fields every MIDI-CI message starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// The channel, group or function block the message concerns.
    pub address: Address,
    /// The message format version (2 for MIDI-CI 1.2).
    pub version: u8,
    /// The sender's MUID.
    pub source: Muid,
    /// The receiver's MUID, or [`Muid::BROADCAST`].
    pub destination: Muid,
}

/// The version this module writes.
pub const VERSION: u8 = 2;

/// Who made a device and which one it is (a SysEx manufacturer ID and the maker's own
/// numbers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeviceInfo {
    /// SysEx manufacturer ID as three 7-bit bytes; a one-byte ID is followed by two zeros.
    pub manufacturer: [u8; 3],
    /// 14 bits.
    pub family: u16,
    /// 14 bits.
    pub model: u16,
    /// Software revision level: four 7-bit bytes in a format the maker chooses.
    pub revision: [u8; 4],
}

/// Capability bits in discovery messages.
pub mod category {
    /// Profile configuration: the device has profiles to inquire about and switch.
    pub const PROFILE_CONFIGURATION: u8 = 0x04;
    /// Property exchange: the device answers property capabilities, get, set and subscribe.
    pub const PROPERTY_EXCHANGE: u8 = 0x08;
    /// Process inquiry: the device can report its MIDI state.
    pub const PROCESS_INQUIRY: u8 = 0x10;
}

/// A profile ID: five bytes (standard profiles start with 0x7E).
pub type Profile = [u8; 5];

/// A list of profiles as they appear in a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profiles<'a>(&'a [u8]);

impl<'a> Profiles<'a> {
    /// How many profiles the list holds.
    pub fn len(&self) -> usize {
        self.0.len() / 5
    }

    /// Whether the list holds no profile.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The profiles, in the order the message lists them.
    pub fn iter(&self) -> impl Iterator<Item = Profile> + 'a {
        self.0
            .chunks_exact(5)
            .map(|chunk| [chunk[0], chunk[1], chunk[2], chunk[3], chunk[4]])
    }
}

/// The body of an ACK or NAK.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Status<'a> {
    /// The message type being answered.
    pub original: u8,
    /// Status code, 7 bits: a [`status`] value in a NAK.
    pub code: u8,
    /// Status data, 7 bits; its meaning depends on `code` (for [`status::BUSY`], the wait
    /// in 100 ms steps).
    pub data: u8,
    /// Five 7-bit bytes whose meaning depends on the message answered and on `code`.
    pub details: [u8; 5],
    /// 7-bit ASCII.
    pub text: &'a [u8],
}

/// NAK status codes (MIDI-CI 1.2 table 16).
pub mod status {
    /// No more detail.
    pub const NAK: u8 = 0x00;
    /// The receiver doesn't support this message type.
    pub const NOT_SUPPORTED: u8 = 0x01;
    /// The receiver doesn't support the message's MIDI-CI version.
    pub const VERSION_NOT_SUPPORTED: u8 = 0x02;
    /// Channel, group or function block not in use.
    pub const NOT_IN_USE: u8 = 0x03;
    /// The profile isn't available at the address the message named.
    pub const PROFILE_NOT_SUPPORTED_ON_TARGET: u8 = 0x04;
    /// The responder ends the inquiry (a MIDI message report it can't finish, say).
    pub const TERMINATE: u8 = 0x20;
    /// A property exchange chunk arrived out of order; its transaction is dropped.
    pub const CHUNKS_OUT_OF_SEQUENCE: u8 = 0x21;
    /// The message failed; sending it again may work.
    pub const RETRY: u8 = 0x40;
    /// The message couldn't be read.
    pub const MALFORMED: u8 = 0x41;
    /// An expected message (a further chunk, say) didn't arrive in time.
    pub const TIMEOUT: u8 = 0x42;
    /// Busy: the status data says when to try again, in 100 ms steps.
    pub const BUSY: u8 = 0x43;
}

/// Process inquiry features (the bitmap in [`Message::ProcessInquiryReply`]).
pub mod process {
    /// The device answers a MIDI message report request
    /// ([`MidiReport`](super::Message::MidiReport)).
    pub const MIDI_MESSAGE_REPORT: u8 = 0x01;
}

/// A property-exchange message: a JSON header and, for messages that carry data, one
/// chunk of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Property<'a> {
    /// Ties replies and chunks to their request, 0..=127; the requester chooses it.
    pub request_id: u8,
    /// JSON, 7-bit.
    pub header: &'a [u8],
    /// Chunks in the whole data set, 1..=16383; 0 while the sender doesn't know.
    pub chunks: u16,
    /// 1-based.
    pub chunk: u16,
    /// This chunk's property data, 7-bit; empty in messages that carry none.
    pub data: &'a [u8],
}

/// A parsed MIDI-CI message. Byte slices borrow from the SysEx it came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message<'a> {
    /// 0x70: who's there?
    Discovery {
        /// The sender's identity.
        device: DeviceInfo,
        /// [`category`] bits the sender supports.
        categories: u8,
        /// Largest SysEx message the sender can receive, in bytes (28 bits).
        max_sysex: u32,
        /// The initiator's output path ID, 7 bits, echoed in the reply so the initiator learns
        /// which of its outputs reached the device; 0 in version 1 messages.
        output_path: u8,
    },
    /// 0x71.
    DiscoveryReply {
        /// The responder's identity.
        device: DeviceInfo,
        /// [`category`] bits the responder supports.
        categories: u8,
        /// Largest SysEx message the responder can receive, in bytes (28 bits).
        max_sysex: u32,
        /// The output path ID of the discovery being answered; 0 in version 1 messages.
        output_path: u8,
        /// The responder's function block number, or 0x7F when it has none; 0 in version 1
        /// messages.
        function_block: u8,
    },
    /// 0x7E: the sender stops using `target`.
    InvalidateMuid {
        /// The MUID being given up.
        target: Muid,
    },
    /// 0x7D.
    Ack(Status<'a>),
    /// 0x7F.
    Nak(Status<'a>),
    /// 0x20.
    ProfileInquiry,
    /// 0x21.
    ProfileInquiryReply {
        /// Profiles switched on at the header's address.
        enabled: Profiles<'a>,
        /// Profiles available at the header's address but switched off.
        disabled: Profiles<'a>,
    },
    /// 0x22: `channels` 0 means the address's own extent.
    ProfileOn {
        /// The profile to switch on at the header's address.
        profile: Profile,
        /// Channels requested for the profile, 14 bits; 0 in version 1 messages.
        channels: u16,
    },
    /// 0x23.
    ProfileOff {
        /// The profile to switch off at the header's address.
        profile: Profile,
    },
    /// 0x24.
    ProfileEnabled {
        /// The profile now on at the header's address.
        profile: Profile,
        /// Channels the profile now uses, 14 bits; 0 in version 1 messages.
        channels: u16,
    },
    /// 0x25.
    ProfileDisabled {
        /// The profile now off at the header's address.
        profile: Profile,
        /// Channels the profile used, 14 bits; 0 in version 1 messages.
        channels: u16,
    },
    /// 0x26: a profile became available (sent to broadcast).
    ProfileAdded {
        /// The profile now available at the header's address.
        profile: Profile,
    },
    /// 0x27: a profile is no longer available (sent to broadcast).
    ProfileRemoved {
        /// The profile no longer available at the header's address.
        profile: Profile,
    },
    /// 0x28: details of a profile; `target` 0x00–0x3F registered, 0x40–0x7F profile
    /// specific.
    ProfileDetails {
        /// The profile asked about.
        profile: Profile,
        /// The inquiry target, 7 bits: which detail of the profile is wanted.
        target: u8,
    },
    /// 0x29.
    ProfileDetailsReply {
        /// The profile asked about.
        profile: Profile,
        /// The inquiry target being answered, 7 bits.
        target: u8,
        /// The detail, 7-bit bytes in the format the target defines.
        data: &'a [u8],
    },
    /// 0x2F: data whose meaning the profile defines.
    ProfileSpecificData {
        /// The profile whose specification defines `data`.
        profile: Profile,
        /// 7-bit bytes; the length field allows up to 28 bits of them.
        data: &'a [u8],
    },
    /// 0x30: how many property requests at once, and the PE version.
    PropertyCapabilities {
        /// Property exchange requests the sender handles at once, 7 bits.
        simultaneous: u8,
        /// Property exchange major version; 0 in version 1 messages.
        major: u8,
        /// Property exchange minor version; 0 in version 1 messages.
        minor: u8,
    },
    /// 0x31.
    PropertyCapabilitiesReply {
        /// Property exchange requests the responder handles at once, 7 bits.
        simultaneous: u8,
        /// Property exchange major version; 0 in version 1 messages.
        major: u8,
        /// Property exchange minor version; 0 in version 1 messages.
        minor: u8,
    },
    /// 0x34 (no data).
    PropertyGet(Property<'a>),
    /// 0x35.
    PropertyGetReply(Property<'a>),
    /// 0x36.
    PropertySet(Property<'a>),
    /// 0x37 (no data).
    PropertySetReply(Property<'a>),
    /// 0x38: a subscription request (`"command":"start"` or `"end"`), or a subscribed
    /// device's update (`"full"`, `"partial"`, `"notify"`).
    PropertySubscribe(Property<'a>),
    /// 0x39.
    PropertySubscribeReply(Property<'a>),
    /// 0x3F: ends a property transaction early (status 144 in its header).
    PropertyNotify(Property<'a>),
    /// 0x40: which process inquiry features the receiver has.
    ProcessInquiry,
    /// 0x41: [`process`] bits.
    ProcessInquiryReply {
        /// [`process`] bits the sender supports.
        features: u8,
    },
    /// 0x42: report the current MIDI state.
    MidiReport(ReportSelection),
    /// 0x43: what the report about to follow holds (`data_control` is not in the message:
    /// 0 when parsed, not written).
    MidiReportReply(ReportSelection),
    /// 0x44: the report is over.
    MidiReportEnd,
    /// 0x72: endpoint information; `status` 0 asks for the product instance ID.
    EndpointInquiry {
        /// Which information is wanted, 7 bits; 0 is the product instance ID.
        status: u8,
    },
    /// 0x73.
    EndpointReply {
        /// The inquiry's `status`, saying what `data` is.
        status: u8,
        /// The information, 7-bit bytes; for status 0 the product instance ID in ASCII.
        data: &'a [u8],
    },
    /// Anything else MIDI-CI: its type and body.
    Other {
        /// The message type byte (Universal SysEx sub-ID 2).
        kind: u8,
        /// Everything after the destination MUID, without the closing F7.
        body: &'a [u8],
    },
}

impl Message<'_> {
    /// The message's type byte (its Universal SysEx sub-ID 2), as an ACK or NAK names the
    /// message it answers.
    pub fn kind(&self) -> u8 {
        match self {
            Message::Discovery { .. } => 0x70,
            Message::DiscoveryReply { .. } => 0x71,
            Message::InvalidateMuid { .. } => 0x7e,
            Message::Ack(_) => 0x7d,
            Message::Nak(_) => 0x7f,
            Message::ProfileInquiry => 0x20,
            Message::ProfileInquiryReply { .. } => 0x21,
            Message::ProfileOn { .. } => 0x22,
            Message::ProfileOff { .. } => 0x23,
            Message::ProfileEnabled { .. } => 0x24,
            Message::ProfileDisabled { .. } => 0x25,
            Message::ProfileAdded { .. } => 0x26,
            Message::ProfileRemoved { .. } => 0x27,
            Message::ProfileDetails { .. } => 0x28,
            Message::ProfileDetailsReply { .. } => 0x29,
            Message::ProfileSpecificData { .. } => 0x2f,
            Message::PropertyCapabilities { .. } => 0x30,
            Message::PropertyCapabilitiesReply { .. } => 0x31,
            Message::PropertyGet(_) => 0x34,
            Message::PropertyGetReply(_) => 0x35,
            Message::PropertySet(_) => 0x36,
            Message::PropertySetReply(_) => 0x37,
            Message::PropertySubscribe(_) => 0x38,
            Message::PropertySubscribeReply(_) => 0x39,
            Message::PropertyNotify(_) => 0x3f,
            Message::ProcessInquiry => 0x40,
            Message::ProcessInquiryReply { .. } => 0x41,
            Message::MidiReport(_) => 0x42,
            Message::MidiReportReply(_) => 0x43,
            Message::MidiReportEnd => 0x44,
            Message::EndpointInquiry { .. } => 0x72,
            Message::EndpointReply { .. } => 0x73,
            Message::Other { kind, .. } => *kind & 0x7f,
        }
    }
}

/// Why a SysEx message wasn't read as MIDI-CI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ParseError {
    /// Not a Universal SysEx MIDI-CI message.
    NotMidiCi,
    /// MIDI-CI, but shorter than its type needs.
    Truncated,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotMidiCi => "not a MIDI-CI message",
            Self::Truncated => "a MIDI-CI message shorter than its type needs",
        })
    }
}

impl std::error::Error for ParseError {}

/// Reads one MIDI-CI message, with or without its F0 and F7.
///
/// # Errors
///
/// [`ParseError::NotMidiCi`] when the bytes aren't a Universal SysEx MIDI-CI message (sub-ID
/// 0x0D) with a full header and a valid device ID; [`ParseError::Truncated`] when the body
/// ends before a field its type has, or before a length it declares.
pub fn parse(sysex: &[u8]) -> Result<(Header, Message<'_>), ParseError> {
    let bytes = sysex.strip_prefix(&[0xf0]).unwrap_or(sysex);
    let bytes = bytes.strip_suffix(&[0xf7]).unwrap_or(bytes);
    if bytes.len() < 13 || bytes[0] != 0x7e || bytes[2] != 0x0d {
        return Err(ParseError::NotMidiCi);
    }
    let address = Address::from_byte(bytes[1]).ok_or(ParseError::NotMidiCi)?;
    let kind = bytes[3];
    let header = Header {
        address,
        version: bytes[4],
        source: Muid::new(u28(&bytes[5..9])),
        destination: Muid::new(u28(&bytes[9..13])),
    };
    let mut body = Reader {
        bytes: &bytes[13..],
        at: 0,
    };
    let v2 = header.version >= 2;
    let message = match kind {
        0x70 | 0x71 => {
            let device = body.device()?;
            let categories = body.byte()?;
            let max_sysex = body.u28()?;
            let output_path = if v2 { body.byte()? } else { 0 };
            if kind == 0x70 {
                Message::Discovery {
                    device,
                    categories,
                    max_sysex,
                    output_path,
                }
            } else {
                Message::DiscoveryReply {
                    device,
                    categories,
                    max_sysex,
                    output_path,
                    function_block: if v2 { body.byte()? } else { 0 },
                }
            }
        }
        0x7e => Message::InvalidateMuid {
            target: Muid::new(body.u28()?),
        },
        0x7d => Message::Ack(body.status()?),
        0x7f => Message::Nak(if v2 {
            body.status()?
        } else {
            Status::default()
        }),
        0x20 => Message::ProfileInquiry,
        0x21 => {
            let enabled = body.u14()? as usize;
            let enabled = Profiles(body.take(enabled * 5)?);
            let disabled = body.u14()? as usize;
            let disabled = Profiles(body.take(disabled * 5)?);
            Message::ProfileInquiryReply { enabled, disabled }
        }
        0x22 => Message::ProfileOn {
            profile: body.profile()?,
            channels: if v2 { body.u14()? } else { 0 },
        },
        0x23 => Message::ProfileOff {
            profile: body.profile()?,
        },
        0x24 | 0x25 => {
            let profile = body.profile()?;
            let channels = if v2 { body.u14()? } else { 0 };
            if kind == 0x24 {
                Message::ProfileEnabled { profile, channels }
            } else {
                Message::ProfileDisabled { profile, channels }
            }
        }
        0x26 => Message::ProfileAdded {
            profile: body.profile()?,
        },
        0x27 => Message::ProfileRemoved {
            profile: body.profile()?,
        },
        0x28 => Message::ProfileDetails {
            profile: body.profile()?,
            target: body.byte()?,
        },
        0x29 => {
            let profile = body.profile()?;
            let target = body.byte()?;
            let length = body.u14()? as usize;
            Message::ProfileDetailsReply {
                profile,
                target,
                data: body.take(length)?,
            }
        }
        0x2f => {
            let profile = body.profile()?;
            let length = body.u28()? as usize;
            Message::ProfileSpecificData {
                profile,
                data: body.take(length)?,
            }
        }
        0x3f => Message::PropertyNotify(body.property()?),
        0x40 => Message::ProcessInquiry,
        0x41 => Message::ProcessInquiryReply {
            features: body.byte()?,
        },
        0x42 => {
            let data_control = body.byte()?;
            let system = body.byte()?;
            body.byte()?; // reserved
            Message::MidiReport(ReportSelection {
                data_control,
                system,
                channel_controllers: body.byte()?,
                notes: body.byte()?,
            })
        }
        0x43 => {
            let system = body.byte()?;
            body.byte()?; // reserved
            Message::MidiReportReply(ReportSelection {
                data_control: 0,
                system,
                channel_controllers: body.byte()?,
                notes: body.byte()?,
            })
        }
        0x44 => Message::MidiReportEnd,
        0x72 => Message::EndpointInquiry {
            status: body.byte()?,
        },
        0x73 => {
            let status = body.byte()?;
            let length = body.u14()? as usize;
            Message::EndpointReply {
                status,
                data: body.take(length)?,
            }
        }
        0x30 | 0x31 => {
            let simultaneous = body.byte()?;
            let (major, minor) = if v2 {
                (body.byte()?, body.byte()?)
            } else {
                (0, 0)
            };
            if kind == 0x30 {
                Message::PropertyCapabilities {
                    simultaneous,
                    major,
                    minor,
                }
            } else {
                Message::PropertyCapabilitiesReply {
                    simultaneous,
                    major,
                    minor,
                }
            }
        }
        0x34..=0x39 => {
            let property = body.property()?;
            match kind {
                0x34 => Message::PropertyGet(property),
                0x35 => Message::PropertyGetReply(property),
                0x36 => Message::PropertySet(property),
                0x37 => Message::PropertySetReply(property),
                0x38 => Message::PropertySubscribe(property),
                _ => Message::PropertySubscribeReply(property),
            }
        }
        _ => Message::Other {
            kind,
            body: &bytes[13..],
        },
    };
    Ok((header, message))
}

/// A field longer than MIDI-CI's 14-bit lengths and chunk numbers allow (16383): property
/// data that size has to be split into chunks (as [`Responder`] does).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooLong;

impl std::fmt::Display for TooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a MIDI-CI field is longer than 16383")
    }
}

impl std::error::Error for TooLong {}

/// Largest length (or chunk number) a 14-bit field holds.
const MAX_U14: usize = 0x3fff;

/// Every length and chunk number `message` writes fits its 14-bit field.
fn fits(message: &Message<'_>) -> bool {
    let property_fits = |property: &Property<'_>, data: bool| {
        property.header.len() <= MAX_U14
            && (!data || property.data.len() <= MAX_U14)
            && usize::from(property.chunks) <= MAX_U14
            && usize::from(property.chunk) <= MAX_U14
    };
    match message {
        Message::Ack(status) | Message::Nak(status) => status.text.len() <= MAX_U14,
        Message::ProfileInquiryReply { enabled, disabled } => {
            enabled.len() <= MAX_U14 && disabled.len() <= MAX_U14
        }
        Message::PropertyGet(property) | Message::PropertySetReply(property) => {
            property_fits(property, false)
        }
        Message::PropertyGetReply(property)
        | Message::PropertySet(property)
        | Message::PropertySubscribe(property)
        | Message::PropertySubscribeReply(property)
        | Message::PropertyNotify(property) => property_fits(property, true),
        Message::ProfileDetailsReply { data, .. } | Message::EndpointReply { data, .. } => {
            data.len() <= MAX_U14
        }
        Message::ProfileSpecificData { data, .. } => data.len() <= 0x0fff_ffff,
        _ => true,
    }
}

/// Appends `message` to `out` as one complete SysEx message (F0 … F7), version 2.
/// Allocates only if `out` needs to grow. A field too long for its 14-bit length is an
/// error and nothing is written (masking the length would desynchronise the receiver).
///
/// # Errors
///
/// [`TooLong`] when a header, property data, status text or profile list is longer than
/// 16383, a chunk number is above 16383, or profile-specific data is longer than its 28-bit
/// length allows.
pub fn encode(header: Header, message: &Message<'_>, out: &mut Vec<u8>) -> Result<(), TooLong> {
    if !fits(message) {
        return Err(TooLong);
    }
    write(header, message, out);
    Ok(())
}

/// [`encode`] for a message that can't be too long: one with no variable-length field
/// (discovery, a NAK without text, profile and process messages), or one whose only such
/// field the caller built to a fixed bound (a status header, a product instance ID).
fn encode_fixed(header: Header, message: &Message<'_>, out: &mut Vec<u8>) {
    debug_assert!(fits(message), "not a fixed-size message: {message:?}");
    write(header, message, out);
}

/// Writes `message`, whose lengths the caller has checked.
fn write(header: Header, message: &Message<'_>, out: &mut Vec<u8>) {
    out.extend_from_slice(&[
        0xf0,
        0x7e,
        header.address.byte(),
        0x0d,
        message.kind(),
        VERSION,
    ]);
    put_u28(out, header.source.value());
    put_u28(out, header.destination.value());
    match *message {
        Message::Discovery {
            device,
            categories,
            max_sysex,
            output_path,
        } => {
            put_device(out, device);
            out.push(categories & 0x7f);
            put_u28(out, max_sysex);
            out.push(output_path & 0x7f);
        }
        Message::DiscoveryReply {
            device,
            categories,
            max_sysex,
            output_path,
            function_block,
        } => {
            put_device(out, device);
            out.push(categories & 0x7f);
            put_u28(out, max_sysex);
            out.push(output_path & 0x7f);
            out.push(function_block & 0x7f);
        }
        Message::InvalidateMuid { target } => put_u28(out, target.value()),
        Message::Ack(status) | Message::Nak(status) => {
            out.extend([status.original, status.code, status.data].map(|byte| byte & 0x7f));
            out.extend(status.details.map(|byte| byte & 0x7f));
            put_u14(out, status.text.len() as u16);
            out.extend(status.text.iter().map(|byte| byte & 0x7f));
        }
        Message::ProfileInquiry => {}
        Message::ProfileInquiryReply { enabled, disabled } => {
            for list in [enabled, disabled] {
                put_u14(out, list.len() as u16);
                out.extend(list.0[..list.len() * 5].iter().map(|byte| byte & 0x7f));
            }
        }
        Message::ProfileOn { profile, channels }
        | Message::ProfileEnabled { profile, channels }
        | Message::ProfileDisabled { profile, channels } => {
            out.extend(profile.map(|byte| byte & 0x7f));
            put_u14(out, channels);
        }
        Message::ProfileOff { profile } => {
            out.extend(profile.map(|byte| byte & 0x7f));
            put_u14(out, 0); // reserved
        }
        Message::ProfileAdded { profile } | Message::ProfileRemoved { profile } => {
            out.extend(profile.map(|byte| byte & 0x7f));
        }
        Message::ProfileDetails { profile, target } => {
            out.extend(profile.map(|byte| byte & 0x7f));
            out.push(target & 0x7f);
        }
        Message::ProfileDetailsReply {
            profile,
            target,
            data,
        } => {
            out.extend(profile.map(|byte| byte & 0x7f));
            out.push(target & 0x7f);
            put_u14(out, data.len() as u16);
            out.extend(data.iter().map(|byte| byte & 0x7f));
        }
        Message::ProfileSpecificData { profile, data } => {
            out.extend(profile.map(|byte| byte & 0x7f));
            put_u28(out, data.len() as u32);
            out.extend(data.iter().map(|byte| byte & 0x7f));
        }
        Message::PropertyNotify(property) => put_property(out, property),
        Message::ProcessInquiry | Message::MidiReportEnd => {}
        Message::ProcessInquiryReply { features } => out.push(features & 0x7f),
        Message::MidiReport(selection) => out.extend(
            [
                selection.data_control,
                selection.system,
                0,
                selection.channel_controllers,
                selection.notes,
            ]
            .map(|byte| byte & 0x7f),
        ),
        Message::MidiReportReply(selection) => out.extend(
            [
                selection.system,
                0,
                selection.channel_controllers,
                selection.notes,
            ]
            .map(|byte| byte & 0x7f),
        ),
        Message::EndpointInquiry { status } => out.push(status & 0x7f),
        Message::EndpointReply { status, data } => {
            out.push(status & 0x7f);
            put_u14(out, data.len() as u16);
            out.extend(data.iter().map(|byte| byte & 0x7f));
        }
        Message::PropertyCapabilities {
            simultaneous,
            major,
            minor,
        }
        | Message::PropertyCapabilitiesReply {
            simultaneous,
            major,
            minor,
        } => out.extend([simultaneous, major, minor].map(|byte| byte & 0x7f)),
        Message::PropertyGet(property) | Message::PropertySetReply(property) => {
            // No data: one chunk of nothing.
            put_property(
                out,
                Property {
                    chunks: 1,
                    chunk: 1,
                    data: &[],
                    ..property
                },
            );
        }
        Message::PropertyGetReply(property)
        | Message::PropertySet(property)
        | Message::PropertySubscribe(property)
        | Message::PropertySubscribeReply(property) => put_property(out, property),
        Message::Other { body, .. } => out.extend(body.iter().map(|byte| byte & 0x7f)),
    }
    out.push(0xf7);
}

/// Profiles to list in a [`Message::ProfileInquiryReply`] being encoded: five bytes per
/// profile, back to back.
pub fn profiles(bytes: &[u8]) -> Profiles<'_> {
    Profiles(&bytes[..bytes.len() / 5 * 5])
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], ParseError> {
        let bytes = self
            .bytes
            .get(self.at..self.at + count)
            .ok_or(ParseError::Truncated)?;
        self.at += count;
        Ok(bytes)
    }

    fn byte(&mut self) -> Result<u8, ParseError> {
        Ok(self.take(1)?[0])
    }

    fn u14(&mut self) -> Result<u16, ParseError> {
        let bytes = self.take(2)?;
        Ok(u16::from(bytes[0] & 0x7f) | (u16::from(bytes[1] & 0x7f) << 7))
    }

    fn u28(&mut self) -> Result<u32, ParseError> {
        Ok(u28(self.take(4)?))
    }

    fn device(&mut self) -> Result<DeviceInfo, ParseError> {
        let manufacturer = self.take(3)?;
        let family = self.u14()?;
        let model = self.u14()?;
        let revision = self.take(4)?;
        Ok(DeviceInfo {
            manufacturer: [manufacturer[0], manufacturer[1], manufacturer[2]],
            family,
            model,
            revision: [revision[0], revision[1], revision[2], revision[3]],
        })
    }

    fn profile(&mut self) -> Result<Profile, ParseError> {
        let bytes = self.take(5)?;
        Ok([bytes[0], bytes[1], bytes[2], bytes[3], bytes[4]])
    }

    fn status(&mut self) -> Result<Status<'a>, ParseError> {
        let original = self.byte()?;
        let code = self.byte()?;
        let data = self.byte()?;
        let details = self.profile()?;
        let length = self.u14()? as usize;
        Ok(Status {
            original,
            code,
            data,
            details,
            text: self.take(length)?,
        })
    }

    fn property(&mut self) -> Result<Property<'a>, ParseError> {
        let request_id = self.byte()?;
        let header_length = self.u14()? as usize;
        let header = self.take(header_length)?;
        let chunks = self.u14()?;
        let chunk = self.u14()?;
        let data_length = self.u14()? as usize;
        Ok(Property {
            request_id,
            header,
            chunks,
            chunk,
            data: self.take(data_length)?,
        })
    }
}

fn u28(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .take(4)
        .enumerate()
        .fold(0, |value, (index, byte)| {
            value | (u32::from(byte & 0x7f) << (7 * index))
        })
}

fn put_u14(out: &mut Vec<u8>, value: u16) {
    out.extend([(value & 0x7f) as u8, ((value >> 7) & 0x7f) as u8]);
}

fn put_u28(out: &mut Vec<u8>, value: u32) {
    out.extend((0..4).map(|index| ((value >> (7 * index)) & 0x7f) as u8));
}

fn put_device(out: &mut Vec<u8>, device: DeviceInfo) {
    out.extend(device.manufacturer.map(|byte| byte & 0x7f));
    put_u14(out, device.family);
    put_u14(out, device.model);
    out.extend(device.revision.map(|byte| byte & 0x7f));
}

fn put_property(out: &mut Vec<u8>, property: Property<'_>) {
    out.push(property.request_id & 0x7f);
    put_u14(out, property.header.len() as u16);
    out.extend(property.header.iter().map(|byte| byte & 0x7f));
    put_u14(out, property.chunks);
    put_u14(out, property.chunk);
    put_u14(out, property.data.len() as u16);
    out.extend(property.data.iter().map(|byte| byte & 0x7f));
}

/// The complete SysEx messages (`F0 … F7`) in `bytes`, one at a time: what
/// [`Responder::handle`] and the [`Initiator`] append to their output, split for an API
/// that sends one message per call (`Block::send_sysex`). Bytes outside a message are
/// skipped; an unterminated message at the end is left out.
pub fn split(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = bytes;
    std::iter::from_fn(move || {
        let start = rest.iter().position(|&byte| byte == 0xf0)?;
        let end = start + rest[start..].iter().position(|&byte| byte == 0xf7)?;
        let message = &rest[start..=end];
        rest = &rest[end + 1..];
        Some(message)
    })
}

/// Devices an initiator or a responder remembers (their MUID and what they said).
const PEERS: usize = 16;
/// The largest SysEx message assumed for a device that hasn't said.
const DEFAULT_MAX_SYSEX: u32 = 512;
/// MIDI-CI's minimum for the largest SysEx message a device takes; a smaller claim is
/// raised to it.
const MIN_MAX_SYSEX: u32 = 128;
/// The largest SysEx message this side takes when it exchanges properties: the
/// initiator's default, and the responder's once property exchange is on.
const PROPERTY_MAX_SYSEX: u32 = 4096;
/// The resources every property-exchange device answers.
const RESOURCE_LIST: &str = "ResourceList";
const DEVICE_INFO: &str = "DeviceInfo";

mod chunks;
mod initiator;
mod json;
mod muid;
mod responder;
mod roles;
pub use crate::state::ReportSelection;
pub use initiator::{Initiator, InitiatorEvent, Peer, PeerProfile, PropertyReply};
pub use muid::Muid;
pub use responder::{
    DeviceNames, ProfileDetailsRequest, PropertyRequest, PropertyStatus, ReportOut, ReportRequest,
    Responder, ResponderEvent,
};
pub use roles::{Events, handle_both};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod initiator_tests;
