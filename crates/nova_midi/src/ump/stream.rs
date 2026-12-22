//! UMP stream messages (message type 0xF, UMP 1.1 section 7.1): endpoint discovery and
//! information, device identity, endpoint name and product instance ID, stream
//! configuration (choosing the MIDI 1.0 or 2.0 protocol and JR timestamps), function
//! block discovery, information and names, start and end of clip. Encoded and parsed per
//! the specification's table 33, plus an [`Endpoint`] that answers discovery and
//! negotiates the protocol.
//!
//! CLAP has no UMP stream: a CLAP host picks the protocol through the note port's
//! dialects. These messages are for UMP transports Nova talks to directly.

pub use super::Form;
use super::{packet_bytes, packet_from_bytes, split};
use crate::ci::DeviceInfo;
use crate::state::Protocol;

/// Endpoint discovery filter bits: which notifications to send.
pub mod filter {
    /// Endpoint discovery: the endpoint info notification.
    pub const ENDPOINT_INFO: u8 = 1 << 0;
    /// Endpoint discovery: the device identity notification.
    pub const DEVICE_IDENTITY: u8 = 1 << 1;
    /// Endpoint discovery: the endpoint name notification.
    pub const ENDPOINT_NAME: u8 = 1 << 2;
    /// Endpoint discovery: the product instance ID notification.
    pub const PRODUCT_INSTANCE_ID: u8 = 1 << 3;
    /// Endpoint discovery: the stream configuration notification.
    pub const STREAM_CONFIGURATION: u8 = 1 << 4;
    /// Function block discovery: the info notification.
    pub const BLOCK_INFO: u8 = 1 << 0;
    /// Function block discovery: the name notification.
    pub const BLOCK_NAME: u8 = 1 << 1;
}

/// Function block discovery's "every block".
pub const ALL_BLOCKS: u8 = 0xff;

/// The UMP version this module writes (1.1).
pub const VERSION: (u8, u8) = (1, 1);

/// One packet of a name or product instance ID: up to 14 bytes (13 for a function block
/// name), padding zeros left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextPart {
    /// Where this packet sits in the text: complete, start, continue or end.
    pub form: Form,
    bytes: [u8; 14],
    len: u8,
}

impl TextPart {
    /// The text bytes this packet carries.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

/// What an endpoint can do (endpoint info notification).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EndpointInfo {
    /// UMP version, major and minor ([`VERSION`]).
    pub version: (u8, u8),
    /// Function blocks declared (0–32).
    pub function_blocks: u8,
    /// The function blocks never change.
    pub static_blocks: bool,
    /// Whether it supports the MIDI 1.0 protocol.
    pub midi1: bool,
    /// Whether it supports the MIDI 2.0 protocol.
    pub midi2: bool,
    /// Whether it can receive JR timestamps.
    pub receives_jr: bool,
    /// Whether it can send JR timestamps.
    pub sends_jr: bool,
}

/// The protocol and JR timestamps a stream uses (stream configuration request and
/// notification). Both JR flags describe the endpoint being configured: the one a request
/// is sent to, which is the one that sends the notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamConfig {
    /// The protocol asked for (in a request) or now in use (in a notification).
    pub protocol: Protocol,
    /// That endpoint gets JR timestamps on what it receives.
    pub receive_jr: bool,
    /// That endpoint puts JR timestamps on what it sends.
    pub transmit_jr: bool,
}

/// A function block (function block info notification).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FunctionBlock {
    /// 0–31.
    pub number: u8,
    /// Whether the block is in use now; an inactive one keeps its number for later.
    pub active: bool,
    /// 0b01 input (receives), 0b10 output (sends), 0b11 both.
    pub direction: u8,
    /// 0 not MIDI 1.0, 1 MIDI 1.0 at full bandwidth, 2 restricted to 31.25 kb/s.
    pub midi1: u8,
    /// 0b01 primarily a receiver, 0b10 a sender, 0b11 both, 0 unknown.
    pub ui_hint: u8,
    /// The first group the block spans, 0..=15.
    pub first_group: u8,
    /// 1–16.
    pub groups: u8,
    /// The MIDI-CI message version it supports (0: none).
    pub ci_version: u8,
    /// SysEx8 streams it handles at once, 0..=255; 0 means it takes no SysEx8.
    pub sysex8_streams: u8,
}

/// A parsed stream message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamMessage {
    /// Endpoint discovery (status 0x00): asks an endpoint to describe itself.
    EndpointDiscovery {
        /// The UMP version the sender implements, major and minor.
        version: (u8, u8),
        /// [`filter`] bits naming the notifications wanted in reply.
        filter: u8,
    },
    /// Endpoint info notification (status 0x01).
    EndpointInfo(EndpointInfo),
    /// Device identity notification (status 0x02): the same identity MIDI-CI discovery carries.
    DeviceIdentity(DeviceInfo),
    /// One packet of the endpoint's name (status 0x03), UTF-8.
    EndpointName(TextPart),
    /// One packet of the product instance ID (status 0x04), ASCII.
    ProductInstanceId(TextPart),
    /// Stream configuration request (status 0x05): asks the endpoint to change protocol or JR
    /// timestamps.
    ConfigurationRequest(StreamConfig),
    /// Stream configuration notification (status 0x06): what the endpoint uses from now on.
    ConfigurationNotification(StreamConfig),
    /// Function block discovery (status 0x10).
    FunctionBlockDiscovery {
        /// The block asked about, 0..=31, or [`ALL_BLOCKS`].
        block: u8,
        /// [`filter::BLOCK_INFO`] and [`filter::BLOCK_NAME`] bits naming the notifications wanted.
        filter: u8,
    },
    /// Function block info notification (status 0x11).
    FunctionBlockInfo(FunctionBlock),
    /// One packet of a function block's name (status 0x12).
    FunctionBlockName {
        /// The block being named, 0..=31.
        block: u8,
        /// The piece of the name this packet carries, up to 13 bytes of UTF-8.
        part: TextPart,
    },
    /// Start of clip (status 0x20): the first message of a MIDI clip file's sequence.
    StartOfClip,
    /// End of clip (status 0x21): nothing follows in the clip.
    EndOfClip,
}

fn word0(form: u32, status: u32, byte2: u8, byte3: u8) -> u32 {
    (0xf << 28) | (form << 26) | (status << 16) | (u32::from(byte2) << 8) | u32::from(byte3)
}

fn protocol_byte(protocol: Protocol) -> u8 {
    match protocol {
        Protocol::Midi1 => 1,
        Protocol::Midi2 => 2,
    }
}

fn jr_byte(receive: bool, transmit: bool) -> u8 {
    (u8::from(receive) << 1) | u8::from(transmit)
}

impl StreamMessage {
    /// The packet. Text messages hold one part; [`text`] splits a whole string.
    pub fn packet(&self) -> [u32; 4] {
        match *self {
            Self::EndpointDiscovery { version, filter } => [
                word0(0, 0x00, version.0, version.1),
                u32::from(filter),
                0,
                0,
            ],
            Self::EndpointInfo(info) => [
                word0(0, 0x01, info.version.0, info.version.1),
                (u32::from((u8::from(info.static_blocks) << 7) | (info.function_blocks & 0x7f))
                    << 24)
                    | (u32::from((u8::from(info.midi2) << 1) | u8::from(info.midi1)) << 8)
                    | u32::from(jr_byte(info.receives_jr, info.sends_jr)),
                0,
                0,
            ],
            Self::DeviceIdentity(device) => {
                let [m0, m1, m2] = device.manufacturer.map(|byte| u32::from(byte & 0x7f));
                let family = u32::from(device.family);
                let model = u32::from(device.model);
                let [r0, r1, r2, r3] = device.revision.map(|byte| u32::from(byte & 0x7f));
                [
                    word0(0, 0x02, 0, 0),
                    (m0 << 16) | (m1 << 8) | m2,
                    ((family & 0x7f) << 24)
                        | (((family >> 7) & 0x7f) << 16)
                        | ((model & 0x7f) << 8)
                        | ((model >> 7) & 0x7f),
                    (r0 << 24) | (r1 << 16) | (r2 << 8) | r3,
                ]
            }
            Self::EndpointName(part) => text_packet(0x03, None, part),
            Self::ProductInstanceId(part) => text_packet(0x04, None, part),
            Self::ConfigurationRequest(config) | Self::ConfigurationNotification(config) => {
                let status = if matches!(self, Self::ConfigurationRequest(_)) {
                    0x05
                } else {
                    0x06
                };
                [
                    word0(
                        0,
                        status,
                        protocol_byte(config.protocol),
                        jr_byte(config.receive_jr, config.transmit_jr),
                    ),
                    0,
                    0,
                    0,
                ]
            }
            Self::FunctionBlockDiscovery { block, filter } => {
                [word0(0, 0x10, block, filter), 0, 0, 0]
            }
            Self::FunctionBlockInfo(block) => [
                word0(
                    0,
                    0x11,
                    (u8::from(block.active) << 7) | (block.number & 0x1f),
                    ((block.ui_hint & 3) << 4) | ((block.midi1 & 3) << 2) | (block.direction & 3),
                ),
                (u32::from(block.first_group & 15) << 24)
                    | (u32::from(block.groups) << 16)
                    | (u32::from(block.ci_version) << 8)
                    | u32::from(block.sysex8_streams),
                0,
                0,
            ],
            Self::FunctionBlockName { block, part } => text_packet(0x12, Some(block), part),
            Self::StartOfClip => [word0(0, 0x20, 0, 0), 0, 0, 0],
            Self::EndOfClip => [word0(0, 0x21, 0, 0), 0, 0, 0],
        }
    }

    /// `None` for other message types, unknown statuses and protocols the specification
    /// doesn't define.
    pub fn parse(packet: [u32; 4]) -> Option<Self> {
        let [w0, w1, w2, w3] = packet;
        if w0 >> 28 != 0xf {
            return None;
        }
        let form = Form::from_bits(w0 >> 26);
        let byte2 = (w0 >> 8) as u8;
        let byte3 = w0 as u8;
        let config = || {
            Some(StreamConfig {
                protocol: match byte2 {
                    1 => Protocol::Midi1,
                    2 => Protocol::Midi2,
                    _ => return None,
                },
                receive_jr: byte3 & 2 != 0,
                transmit_jr: byte3 & 1 != 0,
            })
        };
        Some(match (w0 >> 16) & 0x3ff {
            0x00 => Self::EndpointDiscovery {
                version: (byte2, byte3),
                filter: w1 as u8,
            },
            0x01 => Self::EndpointInfo(EndpointInfo {
                version: (byte2, byte3),
                function_blocks: (w1 >> 24) as u8 & 0x7f,
                static_blocks: w1 & 0x8000_0000 != 0,
                midi2: w1 & 0x200 != 0,
                midi1: w1 & 0x100 != 0,
                receives_jr: w1 & 2 != 0,
                sends_jr: w1 & 1 != 0,
            }),
            0x02 => Self::DeviceIdentity(DeviceInfo {
                manufacturer: [(w1 >> 16) as u8, (w1 >> 8) as u8, w1 as u8].map(|b| b & 0x7f),
                family: u16::from((w2 >> 24) as u8 & 0x7f)
                    | (u16::from((w2 >> 16) as u8 & 0x7f) << 7),
                model: u16::from((w2 >> 8) as u8 & 0x7f) | (u16::from(w2 as u8 & 0x7f) << 7),
                revision: w3.to_be_bytes().map(|b| b & 0x7f),
            }),
            0x03 => Self::EndpointName(text_part(form, packet, 2)),
            0x04 => Self::ProductInstanceId(text_part(form, packet, 2)),
            0x05 => Self::ConfigurationRequest(config()?),
            0x06 => Self::ConfigurationNotification(config()?),
            0x10 => Self::FunctionBlockDiscovery {
                block: byte2,
                filter: byte3,
            },
            0x11 => Self::FunctionBlockInfo(FunctionBlock {
                number: byte2 & 0x1f,
                active: byte2 & 0x80 != 0,
                direction: byte3 & 3,
                midi1: (byte3 >> 2) & 3,
                ui_hint: (byte3 >> 4) & 3,
                first_group: (w1 >> 24) as u8,
                groups: (w1 >> 16) as u8,
                ci_version: (w1 >> 8) as u8,
                sysex8_streams: w1 as u8,
            }),
            0x12 => Self::FunctionBlockName {
                block: byte2,
                part: text_part(form, packet, 3),
            },
            0x20 => Self::StartOfClip,
            0x21 => Self::EndOfClip,
            _ => return None,
        })
    }
}

fn text_part(form: Form, packet: [u32; 4], start: usize) -> TextPart {
    let all = packet_bytes(packet);
    let mut bytes = [0; 14];
    let data = &all[start..];
    // Zeros pad the last packet.
    let len = data.iter().position(|&b| b == 0).unwrap_or(data.len());
    bytes[..len].copy_from_slice(&data[..len]);
    TextPart {
        form,
        bytes,
        len: len as u8,
    }
}

fn text_packet(status: u32, block: Option<u8>, part: TextPart) -> [u32; 4] {
    let mut bytes = [0u8; 16];
    let start = if let Some(block) = block {
        bytes[2] = block;
        3
    } else {
        2
    };
    let data = &part.bytes()[..part.bytes().len().min(16 - start)];
    bytes[start..start + data.len()].copy_from_slice(data);
    let mut packet = packet_from_bytes(bytes);
    packet[0] |= word0(part.form.bits(), status, 0, 0);
    packet
}

/// Which text message [`text`] writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKind {
    /// At most 98 bytes of UTF-8.
    EndpointName,
    /// At most 42 bytes of ASCII.
    ProductInstanceId,
    /// Function block `n`'s name: at most 91 bytes of UTF-8.
    FunctionBlockName(u8),
}

impl TextKind {
    fn limit(self) -> usize {
        match self {
            TextKind::EndpointName => 98,
            TextKind::ProductInstanceId => 42,
            TextKind::FunctionBlockName(_) => 91,
        }
    }

    fn per_packet(self) -> usize {
        match self {
            TextKind::FunctionBlockName(_) => 13,
            _ => 14,
        }
    }
}

/// [`text`], with a `value` longer than the message allows cut to the longest whole
/// characters that fit: a discovery always gets its answer.
fn fitted_text(kind: TextKind, value: &str, emit: impl FnMut([u32; 4])) {
    let fits = (0..=value.len().min(kind.limit()))
        .rev()
        .find(|&end| value.is_char_boundary(end))
        .unwrap_or(0);
    let sent = text(kind, &value[..fits], emit);
    debug_assert!(sent, "text cut to the limit fits");
}

/// `text` as the packets of one name or ID message (complete, or start, continues and
/// end). False, with nothing emitted, if it is longer than the message allows.
pub fn text(kind: TextKind, text: &str, mut emit: impl FnMut([u32; 4])) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() > kind.limit() {
        return false;
    }
    for (form, chunk) in split(bytes, kind.per_packet()) {
        let mut part = TextPart {
            form,
            bytes: [0; 14],
            len: chunk.len() as u8,
        };
        part.bytes[..chunk.len()].copy_from_slice(chunk);
        emit(
            match kind {
                TextKind::EndpointName => StreamMessage::EndpointName(part),
                TextKind::ProductInstanceId => StreamMessage::ProductInstanceId(part),
                TextKind::FunctionBlockName(block) => {
                    StreamMessage::FunctionBlockName { block, part }
                }
            }
            .packet(),
        );
    }
    true
}

/// Rejoins a name or ID from its packets. Doesn't allocate.
#[derive(Debug, Clone)]
pub struct TextCollector {
    bytes: [u8; 98],
    len: usize,
    started: bool,
}

impl Default for TextCollector {
    fn default() -> Self {
        Self {
            bytes: [0; 98],
            len: 0,
            started: false,
        }
    }
}

impl TextCollector {
    /// One part; the whole text once its last part arrives (a part out of order starts
    /// over).
    pub fn feed(&mut self, part: TextPart) -> Option<&[u8]> {
        if part.form.begins() {
            self.len = 0;
            self.started = true;
        } else if !self.started {
            return None;
        }
        let data = part.bytes();
        let room = self.bytes.len() - self.len;
        let take = data.len().min(room);
        self.bytes[self.len..self.len + take].copy_from_slice(&data[..take]);
        self.len += take;
        if part.form.ends() {
            self.started = false;
            return Some(&self.bytes[..self.len]);
        }
        None
    }
}

/// A UMP endpoint's side of discovery and protocol negotiation (UMP 1.1 section 7.1.6):
/// answers endpoint discovery with the notifications its filter asks for, function block
/// discovery with each block's info and name, and a stream configuration request with
/// the configuration it now uses (the requested protocol if it supports it; JR timestamps
/// only if it supports them).
#[derive(Debug, Clone)]
pub struct Endpoint {
    /// Sent as the endpoint info notification; its `midi1`, `midi2` and JR flags also decide
    /// which stream configuration requests are honoured.
    pub info: EndpointInfo,
    /// The identity sent in the device identity notification.
    pub device: DeviceInfo,
    /// Endpoint name, UTF-8; sent over as many packets as it needs. Like the two below,
    /// one longer than its message allows ([`TextKind`]) is sent cut to what fits.
    pub name: &'static str,
    /// Product instance ID, ASCII, unique to this unit (a serial number); sent like the name.
    pub product_instance_id: &'static str,
    /// Each function block with its name, answered to function block discovery.
    pub blocks: Vec<(FunctionBlock, &'static str)>,
    config: StreamConfig,
}

impl Endpoint {
    /// Starts in `protocol` (which `info` must support), without JR timestamps.
    pub fn new(
        info: EndpointInfo,
        device: DeviceInfo,
        name: &'static str,
        product_instance_id: &'static str,
        protocol: Protocol,
    ) -> Self {
        Self {
            info,
            device,
            name,
            product_instance_id,
            blocks: Vec::new(),
            config: StreamConfig {
                protocol,
                receive_jr: false,
                transmit_jr: false,
            },
        }
    }

    /// The configuration in use.
    pub fn config(&self) -> StreamConfig {
        self.config
    }

    /// One received packet; replies go to `emit`. Returns the new configuration when a
    /// request changed it.
    pub fn handle(
        &mut self,
        packet: [u32; 4],
        mut emit: impl FnMut([u32; 4]),
    ) -> Option<StreamConfig> {
        match StreamMessage::parse(packet)? {
            StreamMessage::EndpointDiscovery { filter: bits, .. } => {
                if bits & filter::ENDPOINT_INFO != 0 {
                    let info = EndpointInfo {
                        version: VERSION,
                        function_blocks: self.blocks.len() as u8,
                        ..self.info
                    };
                    emit(StreamMessage::EndpointInfo(info).packet());
                }
                if bits & filter::DEVICE_IDENTITY != 0 {
                    emit(StreamMessage::DeviceIdentity(self.device).packet());
                }
                if bits & filter::ENDPOINT_NAME != 0 {
                    fitted_text(TextKind::EndpointName, self.name, &mut emit);
                }
                if bits & filter::PRODUCT_INSTANCE_ID != 0 {
                    fitted_text(
                        TextKind::ProductInstanceId,
                        self.product_instance_id,
                        &mut emit,
                    );
                }
                if bits & filter::STREAM_CONFIGURATION != 0 {
                    emit(StreamMessage::ConfigurationNotification(self.config).packet());
                }
                None
            }
            StreamMessage::ConfigurationRequest(requested) => {
                let supported = match requested.protocol {
                    Protocol::Midi1 => self.info.midi1,
                    Protocol::Midi2 => self.info.midi2,
                };
                let old = self.config;
                if supported {
                    self.config.protocol = requested.protocol;
                }
                // The request's receive flag is about the endpoint receiving.
                self.config.receive_jr = requested.receive_jr && self.info.receives_jr;
                self.config.transmit_jr = requested.transmit_jr && self.info.sends_jr;
                emit(StreamMessage::ConfigurationNotification(self.config).packet());
                (self.config != old).then_some(self.config)
            }
            StreamMessage::FunctionBlockDiscovery {
                block,
                filter: bits,
            } => {
                for (info, name) in &self.blocks {
                    if block != ALL_BLOCKS && block != info.number {
                        continue;
                    }
                    if bits & filter::BLOCK_INFO != 0 {
                        emit(StreamMessage::FunctionBlockInfo(*info).packet());
                    }
                    if bits & filter::BLOCK_NAME != 0 {
                        fitted_text(TextKind::FunctionBlockName(info.number), name, &mut emit);
                    }
                }
                None
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
