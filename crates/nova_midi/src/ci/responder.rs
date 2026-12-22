//! The MIDI-CI responder a plugin runs: discovery, profiles, property exchange, process
//! inquiry and endpoint inquiries.

use super::{
    Address, DEFAULT_MAX_SYSEX, DeviceInfo, Header, Message, Muid, PEERS, Profile, Profiles,
    Status, VERSION, category, encode, encode_fixed, parse, process, status,
};
use crate::state::{MidiState, Protocol, ReportSelection, Reported};

mod properties;
mod reports;

pub use properties::{DeviceNames, PropertyStatus};

/// What a [`Responder`] tells the plugin after a message it handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponderEvent<'a> {
    /// A profile the plugin offers was switched on or off by the sender.
    ProfileChanged {
        /// The profile, one of those the plugin offers.
        profile: Profile,
        /// The profile's new state; the responder has already broadcast the report of it.
        enabled: bool,
    },
    /// The sender asks for one of the plugin's property resources: answer with
    /// [`Responder::reply_get`].
    PropertyGet {
        /// Pass to [`Responder::reply_get`]: it carries who asked and the request ID.
        request: PropertyRequest,
        /// The `resource` named in the request's header.
        resource: &'a str,
    },
    /// The sender set one of the plugin's property resources (every chunk received):
    /// apply `data` and answer with [`Responder::reply_set`].
    PropertySet {
        /// Pass to [`Responder::reply_set`]: it carries who asked and the request ID.
        request: PropertyRequest,
        /// The `resource` named in the request's header.
        resource: &'a str,
        /// The new value: the property data of every chunk, joined (JSON, 7-bit).
        data: &'a [u8],
    },
    /// The sender asks about one of the plugin's profiles (MIDI-CI 1.2 section 7.6):
    /// answer with [`Responder::reply_profile_details`].
    ProfileDetails {
        /// Pass to [`Responder::reply_profile_details`]: it carries who asked and at which
        /// address.
        request: ProfileDetailsRequest,
        /// The profile asked about, one of those the plugin offers.
        profile: Profile,
        /// The inquiry target, 7 bits: 0x00–0x3F registered, 0x40–0x7F profile specific.
        target: u8,
    },
    /// The sender asks for a MIDI message report (process inquiry): call
    /// [`Responder::midi_report`] with the plugin's [`MidiState`].
    MidiReport(ReportRequest),
}

/// A profile details inquiry to answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProfileDetailsRequest {
    source: Muid,
    address: Address,
    profile: Profile,
    target: u8,
}

/// A MIDI message report to send ([`Responder::midi_report`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReportRequest {
    source: Muid,
    address: Address,
    /// The protocol the report goes out in.
    protocol: Protocol,
    /// What was asked for, cut down to what the responder reports.
    pub selection: ReportSelection,
}

/// What [`Responder::midi_report`] sends, in order: the reply (SysEx), the report's MIDI
/// messages, the end (SysEx). Send each as it comes, on the same output and at the same
/// time, so the receiver sees them in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportOut<'a> {
    /// A complete MIDI-CI SysEx message.
    SysEx(&'a [u8]),
    /// One MIDI message of the report.
    Midi(Reported),
}

/// A property request to answer: who asked, and the request ID their reply must carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PropertyRequest {
    source: Muid,
    address: Address,
    request_id: u8,
    /// The largest SysEx message the requester takes (from its discovery; 512 if unknown).
    max_sysex: u32,
}

/// MIDI-CI message types that are replies, reports or notifications: nobody waits for an
/// answer to one, so an unrecognised message of these types gets no NAK.
fn is_unanswered_reply(kind: u8) -> bool {
    matches!(
        kind,
        0x21 | 0x24
            ..=0x27
                | 0x29
                | 0x2f
                | 0x31
                | 0x35
                | 0x37
                | 0x39
                | 0x3f
                | 0x41
                | 0x43
                | 0x44
                | 0x71
                | 0x73
                | 0x7d
                | 0x7e
                | 0x7f
    )
}

/// The smallest SysEx message size recorded for a device (MIDI-CI's minimum).
const MIN_MAX_SYSEX: u32 = 128;

/// A profile the plugin offers.
#[derive(Debug, Clone, Copy)]
struct OfferedProfile {
    profile: Profile,
    enabled: bool,
}

/// A device that discovered this one.
#[derive(Debug, Clone, Copy)]
struct Peer {
    muid: Muid,
    /// The largest SysEx message it takes.
    max_sysex: u32,
}

/// The MIDI-CI side of a plugin: answers discovery, profile inquiries and profile on/off
/// requests, and, with [`with_properties`], property exchange: `ResourceList` and
/// `DeviceInfo` itself, the plugin's own resources through
/// [`ResponderEvent::PropertyGet`] / [`ResponderEvent::PropertySet`]. Other MIDI-CI
/// requests addressed to it get a NAK. Feed it the SysEx the DSP receives
/// (`Block::sysex`) and send what it writes to `out` (`Block::send_sysex`).
///
/// MIDI-CI 1.2 (section 3.3.3) lets a device broadcast discovery and invalidate MUID, and
/// no other request. Profile and process inquiries that come broadcast all the same are
/// answered, since an answer changes nothing; requests that change something or open a
/// transaction (profile on/off, property exchange) are served only when addressed to
/// this responder, so one stray broadcast can't reconfigure every device on the port.
///
/// Allocates in [`new`](Self::new) and [`with_properties`]. Discovery and profiles then
/// don't allocate, given room in `out` (a profile reply needs 20 + 5 bytes per profile).
/// The built-in property replies may grow its buffers the first time.
///
/// [`with_properties`]: Self::with_properties
#[derive(Debug, Clone)]
pub struct Responder {
    muid: Muid,
    device: DeviceInfo,
    max_sysex: u32,
    profiles: Vec<OfferedProfile>,
    peers: Vec<Peer>,
    properties: properties::PropertyExchange,
    scratch: Vec<u8>,
    /// Process inquiry: the protocol MIDI message reports go out in (`None`: not served).
    process: Option<Protocol>,
    /// The endpoint's product instance ID (empty: endpoint inquiries get a NAK).
    product_instance_id: String,
}

impl Responder {
    /// `muid` from [`Muid::from_random`]; `profiles` the profiles the plugin supports,
    /// all off.
    pub fn new(muid: Muid, device: DeviceInfo, profiles: &[Profile]) -> Self {
        Self {
            muid,
            device,
            max_sysex: DEFAULT_MAX_SYSEX,
            profiles: profiles
                .iter()
                .map(|&profile| OfferedProfile {
                    profile,
                    enabled: false,
                })
                .collect(),
            peers: Vec::with_capacity(PEERS),
            properties: properties::PropertyExchange::default(),
            scratch: Vec::with_capacity(profiles.len() * 5),
            process: None,
            product_instance_id: String::new(),
        }
    }

    /// Turns on process inquiry: MIDI message reports (from the plugin's [`MidiState`],
    /// through [`ResponderEvent::MidiReport`]) in `protocol`, the one the plugin sends its
    /// MIDI in.
    pub fn with_process_inquiry(mut self, protocol: Protocol) -> Self {
        self.process = Some(protocol);
        self.scratch.reserve(32);
        self
    }

    /// Answers endpoint inquiries with `id`, the product instance ID (MIDI-CI 1.2 section
    /// 5.8: ASCII 32–126, at most 16 bytes; anything else is dropped).
    pub fn with_product_instance_id(mut self, id: &str) -> Self {
        self.product_instance_id = id
            .bytes()
            .filter(|byte| (32..=126).contains(byte))
            .take(16)
            .map(char::from)
            .collect();
        self
    }

    /// This responder's MUID.
    pub fn muid(&self) -> Muid {
        self.muid
    }

    /// Whether `profile` is offered and switched on.
    pub fn is_enabled(&self, profile: Profile) -> bool {
        self.offered(profile).is_some_and(|offered| offered.enabled)
    }

    fn offered(&self, profile: Profile) -> Option<&OfferedProfile> {
        self.profiles
            .iter()
            .find(|offered| offered.profile == profile)
    }

    fn categories(&self) -> u8 {
        let mut categories = 0;
        if !self.profiles.is_empty() {
            categories |= category::PROFILE_CONFIGURATION;
        }
        if self.properties.is_on() {
            categories |= category::PROPERTY_EXCHANGE;
        }
        if self.process.is_some() {
            categories |= category::PROCESS_INQUIRY;
        }
        categories
    }

    fn max_sysex_of(&self, muid: Muid) -> u32 {
        self.peers
            .iter()
            .find(|peer| peer.muid == muid)
            .map_or(DEFAULT_MAX_SYSEX, |peer| peer.max_sysex)
    }

    /// The header of a message from this responder to `destination` at `address`.
    fn header(&self, address: Address, destination: Muid) -> Header {
        Header {
            address,
            version: VERSION,
            source: self.muid,
            destination,
        }
    }

    /// Handles one SysEx message. Replies are appended to `out` as complete SysEx; the
    /// return value says whether the plugin should act on something.
    pub fn handle<'a>(
        &'a mut self,
        sysex: &'a [u8],
        out: &mut Vec<u8>,
    ) -> Option<ResponderEvent<'a>> {
        let (header, message) = parse(sysex).ok()?;
        let to_us = header.destination == self.muid;
        if header.source == self.muid || !(to_us || header.destination.is_broadcast()) {
            return None;
        }
        let properties = to_us && self.properties.is_on();
        match message {
            Message::Discovery { max_sysex, .. } => {
                self.answer_discovery(header.source, max_sysex, out);
                None
            }
            Message::InvalidateMuid { target } => {
                // That device is gone (or is starting over under a new MUID): forget it.
                self.peers.retain(|peer| peer.muid != target);
                self.properties.forget(target);
                None
            }
            Message::ProfileInquiry => {
                self.list_profiles(header, &message, out);
                None
            }
            Message::ProfileOn { profile, .. } if to_us => {
                self.switch_profile(header, &message, profile, true, out)
            }
            Message::ProfileOff { profile } if to_us => {
                self.switch_profile(header, &message, profile, false, out)
            }
            Message::ProfileDetails { profile, target } if to_us => {
                if self.offered(profile).is_none() {
                    let code = status::PROFILE_NOT_SUPPORTED_ON_TARGET;
                    self.nak(header.address, header.source, &message, code, profile, out);
                    return None;
                }
                Some(ResponderEvent::ProfileDetails {
                    request: ProfileDetailsRequest {
                        source: header.source,
                        address: header.address,
                        profile,
                        target,
                    },
                    profile,
                    target,
                })
            }
            Message::ProcessInquiry if self.process.is_some() => {
                encode_fixed(
                    self.header(Address::FunctionBlock, header.source),
                    &Message::ProcessInquiryReply {
                        features: process::MIDI_MESSAGE_REPORT,
                    },
                    out,
                );
                None
            }
            Message::MidiReport(requested) if to_us => {
                let Some(protocol) = self.process else {
                    self.refuse(header, &message, out);
                    return None;
                };
                let channel = match header.address {
                    Address::Channel(channel) => Some(channel),
                    _ => None,
                };
                Some(ResponderEvent::MidiReport(ReportRequest {
                    source: header.source,
                    address: header.address,
                    protocol,
                    selection: MidiState::supported(requested, protocol, channel),
                }))
            }
            Message::EndpointInquiry { status: 0 }
                if to_us && !self.product_instance_id.is_empty() =>
            {
                // The ID is at most 16 bytes.
                encode_fixed(
                    self.header(Address::FunctionBlock, header.source),
                    &Message::EndpointReply {
                        status: 0,
                        data: self.product_instance_id.as_bytes(),
                    },
                    out,
                );
                None
            }
            Message::PropertyCapabilities { .. } if properties => {
                encode_fixed(
                    self.header(header.address, header.source),
                    &Message::PropertyCapabilitiesReply {
                        simultaneous: 1,
                        major: 0,
                        minor: 2,
                    },
                    out,
                );
                None
            }
            Message::PropertyGet(property) if properties => self.get(header, property, out),
            Message::PropertySet(property) if properties => {
                self.set(header, &message, property, out)
            }
            Message::PropertySubscribe(property) if properties => {
                self.subscribe(header, property, out);
                None
            }
            // Inquiries this responder doesn't serve (property exchange that is off,
            // process inquiry without a protocol, endpoint inquiries without an ID or with
            // a status it doesn't know, messages it doesn't recognise), sent to it alone:
            // a NAK, so the sender doesn't wait for a reply. Broadcasts, and replies,
            // reports and notifications, are left alone.
            Message::PropertyCapabilities { .. }
            | Message::PropertyGet(_)
            | Message::PropertySet(_)
            | Message::ProcessInquiry
            | Message::EndpointInquiry { .. }
                if to_us =>
            {
                self.refuse(header, &message, out);
                None
            }
            Message::Other { kind, .. } if to_us && !is_unanswered_reply(kind) => {
                self.refuse(header, &message, out);
                None
            }
            _ => None,
        }
    }

    fn answer_discovery(&mut self, source: Muid, max_sysex: u32, out: &mut Vec<u8>) {
        // Remember how much it takes, for property replies. MIDI-CI devices take at least
        // 128 bytes; a smaller claim would only split replies into crumbs.
        let max_sysex = max_sysex.max(MIN_MAX_SYSEX);
        if let Some(peer) = self.peers.iter_mut().find(|peer| peer.muid == source) {
            peer.max_sysex = max_sysex;
        } else if self.peers.len() < PEERS {
            self.peers.push(Peer {
                muid: source,
                max_sysex,
            });
        }
        encode_fixed(
            self.header(Address::FunctionBlock, source),
            &Message::DiscoveryReply {
                device: self.device,
                categories: self.categories(),
                max_sysex: self.max_sysex,
                output_path: 0,
                function_block: 0x7f,
            },
            out,
        );
    }

    fn list_profiles(&mut self, header: Header, inquiry: &Message<'_>, out: &mut Vec<u8>) {
        // Enabled profiles, then disabled ones, in one scratch buffer.
        self.scratch.clear();
        for wanted in [true, false] {
            for offered in &self.profiles {
                if offered.enabled == wanted {
                    self.scratch.extend_from_slice(&offered.profile);
                }
            }
        }
        let enabled = self.profiles.iter().filter(|p| p.enabled).count() * 5;
        let (enabled, disabled) = self.scratch.split_at(enabled);
        let sent = encode(
            self.header(header.address, header.source),
            &Message::ProfileInquiryReply {
                enabled: Profiles(enabled),
                disabled: Profiles(disabled),
            },
            out,
        );
        if sent.is_err() {
            // More profiles than a reply can count.
            self.nak(
                header.address,
                header.source,
                inquiry,
                status::NAK,
                [0; 5],
                out,
            );
        }
    }

    fn switch_profile(
        &mut self,
        header: Header,
        request: &Message<'_>,
        profile: Profile,
        enable: bool,
        out: &mut Vec<u8>,
    ) -> Option<ResponderEvent<'static>> {
        let Some(offered) = self
            .profiles
            .iter_mut()
            .find(|offered| offered.profile == profile)
        else {
            let code = status::PROFILE_NOT_SUPPORTED_ON_TARGET;
            self.nak(header.address, header.source, request, code, profile, out);
            return None;
        };
        let changed = offered.enabled != enable;
        offered.enabled = enable;
        // The report goes to everyone listening, not just the sender.
        let report = if enable {
            Message::ProfileEnabled {
                profile,
                channels: 0,
            }
        } else {
            Message::ProfileDisabled {
                profile,
                channels: 0,
            }
        };
        encode_fixed(self.header(header.address, Muid::BROADCAST), &report, out);
        changed.then_some(ResponderEvent::ProfileChanged {
            profile,
            enabled: enable,
        })
    }

    /// Says an inquiry isn't served here, so its sender doesn't wait for a reply.
    fn refuse(&self, header: Header, inquiry: &Message<'_>, out: &mut Vec<u8>) {
        let code = status::NOT_SUPPORTED;
        self.nak(header.address, header.source, inquiry, code, [0; 5], out);
    }

    /// Refuses `request` from `requester`, received at `address`: a NAK with `code` and
    /// five detail bytes (the profile for profile messages, the request ID first for
    /// property messages).
    fn nak(
        &self,
        address: Address,
        requester: Muid,
        request: &Message<'_>,
        code: u8,
        details: [u8; 5],
        out: &mut Vec<u8>,
    ) {
        encode_fixed(
            self.header(address, requester),
            &Message::Nak(Status {
                original: request.kind(),
                code,
                details,
                ..Status::default()
            }),
            out,
        );
    }
}
