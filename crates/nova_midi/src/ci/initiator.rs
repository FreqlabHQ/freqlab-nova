//! The MIDI-CI initiator a plugin runs to talk to other devices: discovery, profile
//! inquiries and switching, property exchange (get, set, subscribe) with replies
//! reassembled from their chunks, process inquiry and endpoint inquiries. It keeps what it
//! learns about each device ([`Peer`]): its discovery answer, profile states, resource
//! list and device information.
//!
//! There is no timer: a request that never gets an answer keeps its slot until
//! [`Initiator::abort`] (or until the device's MUID is invalidated).

use super::chunks::{Arrival, ChunkSequence, is_last};
use super::{
    Address, DEVICE_INFO, DeviceInfo, Header, MIN_MAX_SYSEX, Message, Muid, PEERS,
    PROPERTY_MAX_SYSEX, Profile, Profiles, Property, PropertyStatus, RESOURCE_LIST, Status,
    VERSION, encode_fixed, json, parse, status,
};
use crate::state::ReportSelection;

mod requests;

/// Property requests in flight at once (and subscription updates being reassembled).
const SLOTS: usize = 8;
/// Request slots incoming subscription updates may hold at once (the rest stay free for
/// this side's own requests), and per peer.
const UPDATE_SLOTS: usize = SLOTS / 2;
const UPDATE_SLOTS_PER_PEER: usize = 2;
/// Profiles remembered per peer; a peer announcing more is ignored past this.
const PROFILES_PER_PEER: usize = 256;
/// Subscriptions held at once.
const SUBSCRIPTIONS: usize = 16;
/// Property data reassembled per request unless [`Initiator::with_property_limit`] says.
const DEFAULT_PROPERTY_LIMIT: usize = 16 * 1024;
/// The PE status a notify carries to abort a transaction.
const ABORT_STATUS: &str = "144";

/// What the initiator knows about a device that answered its discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    /// The MUID it answered discovery with; requests to it are addressed by this.
    pub muid: Muid,
    /// The identity in its discovery reply.
    pub device: DeviceInfo,
    /// [`super::category`] bits.
    pub categories: u8,
    /// Largest SysEx message it can receive, in bytes; never below MIDI-CI's minimum of 128.
    pub max_sysex: u32,
    /// Its function block number, or 0x7F when it has none.
    pub function_block: u8,
    /// Property requests it takes at once, once its capabilities reply arrived.
    pub simultaneous: Option<u8>,
    /// Its [`super::process`] features, once its process inquiry reply arrived.
    pub process_features: Option<u8>,
    /// Its product instance ID, once its endpoint reply arrived.
    pub product_instance_id: Option<String>,
    /// Its profiles, from its inquiry replies and reports.
    pub profiles: Vec<PeerProfile>,
    /// The last `ResourceList` property data it sent (JSON); empty until one arrives.
    pub resource_list: Vec<u8>,
    /// The last `DeviceInfo` property data it sent (JSON); empty until one arrives.
    pub device_info: Vec<u8>,
}

/// A profile a device has at one address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerProfile {
    /// Where the profile applies: a channel, the group or the function block.
    pub address: Address,
    /// The five-byte profile ID.
    pub profile: Profile,
    /// Whether it is switched on.
    pub enabled: bool,
}

impl Peer {
    /// Whether `profile` is on at `address`; `None` if the device didn't list it there.
    pub fn profile(&self, address: Address, profile: Profile) -> Option<bool> {
        self.profiles
            .iter()
            .find(|entry| entry.address == address && entry.profile == profile)
            .map(|entry| entry.enabled)
    }

    /// Records a profile switched on or off (added, if it's new and there is room), or
    /// with `None` removed.
    fn set_profile(&mut self, address: Address, profile: Profile, enabled: Option<bool>) {
        let index = self
            .profiles
            .iter()
            .position(|entry| entry.address == address && entry.profile == profile);
        match (index, enabled) {
            (Some(index), Some(enabled)) => self.profiles[index].enabled = enabled,
            (None, Some(enabled)) if self.profiles.len() < PROFILES_PER_PEER => {
                self.profiles.push(PeerProfile {
                    address,
                    profile,
                    enabled,
                });
            }
            (Some(index), None) => {
                self.profiles.remove(index);
            }
            (None, _) => {}
        }
    }
}

/// A complete property reply: its request, status (HTTP style: 200 ok, 404 not found…),
/// header and data (JSON, reassembled from every chunk).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PropertyReply<'a> {
    /// MUID of the device that answered.
    pub muid: Muid,
    /// The request ID [`Initiator::get`] returned.
    pub request_id: u8,
    /// The resource that was asked for.
    pub resource: &'a str,
    /// The `status` of the reply's header (200 when it names none); 413 when the data outgrew
    /// [`Initiator::with_property_limit`], in which case `data` is only the chunks that
    /// arrived before the limit was passed.
    pub status: u16,
    /// The JSON header of the reply's first chunk.
    pub header: &'a [u8],
    /// The property data of every chunk, joined.
    pub data: &'a [u8],
}

/// What a message told the [`Initiator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitiatorEvent<'a> {
    /// A device answered discovery (or answered again): see [`Initiator::peer`].
    Discovered {
        /// MUID of the device that answered.
        muid: Muid,
    },
    /// A device's MUID was invalidated: it's forgotten, with its requests and
    /// subscriptions.
    PeerLost {
        /// The MUID that was invalidated.
        muid: Muid,
    },
    /// Another device uses this initiator's MUID, or invalidated it: pick a new one with
    /// [`Initiator::set_muid`].
    MuidCollision,
    /// A device listed its profiles at `address`.
    Profiles {
        /// MUID of the device that answered.
        muid: Muid,
        /// The address the list is for.
        address: Address,
        /// Profiles switched on there.
        enabled: Profiles<'a>,
        /// Profiles available there but switched off.
        disabled: Profiles<'a>,
    },
    /// A device switched a profile on or off, or added (`Some(false)` when off) or removed
    /// (`None`) one.
    ProfileChanged {
        /// MUID of the device reporting the change.
        muid: Muid,
        /// The address the profile changed at.
        address: Address,
        /// The profile that changed.
        profile: Profile,
        /// `Some(true)` switched on, `Some(false)` switched off or newly added, `None` removed.
        enabled: Option<bool>,
    },
    /// A device's answer to [`Initiator::inquire_profile_details`].
    ProfileDetails {
        /// MUID of the device that answered.
        muid: Muid,
        /// The address the profile is at.
        address: Address,
        /// The profile asked about.
        profile: Profile,
        /// The inquiry target being answered, 7 bits.
        target: u8,
        /// The detail, 7-bit bytes in the format the target defines.
        data: &'a [u8],
    },
    /// A device said how many property requests it takes at once.
    PropertyCapabilities {
        /// MUID of the device that answered.
        muid: Muid,
        /// Requests it takes at once, as it sent it ([`Peer::simultaneous`] keeps at least 1).
        simultaneous: u8,
    },
    /// Every chunk of the answer to [`Initiator::get`] arrived.
    GetReply(PropertyReply<'a>),
    /// The answer to [`Initiator::set`].
    SetReply {
        /// MUID of the device that answered.
        muid: Muid,
        /// The request ID [`Initiator::set`] returned.
        request_id: u8,
        /// The `status` of the reply's header (200 when it names none).
        status: u16,
    },
    /// The answer to [`Initiator::subscribe`]: `subscribe_id` when it took.
    Subscribed {
        /// MUID of the device that answered.
        muid: Muid,
        /// The request ID [`Initiator::subscribe`] returned.
        request_id: u8,
        /// The `status` of the reply's header (200 when it names none).
        status: u16,
        /// The reply's `subscribeId`; `None` when the device refused or sent none.
        subscribe_id: Option<&'a str>,
    },
    /// A subscribed resource changed (`command` `"full"`, `"partial"` or `"notify"`); the
    /// initiator has answered it. An update whose data outgrows
    /// [`Initiator::with_property_limit`] is answered with status 413 and not reported.
    SubscriptionUpdate {
        /// MUID of the device the resource belongs to.
        muid: Muid,
        /// The subscribed resource.
        resource: &'a str,
        /// The update's `command`; empty when its header has none.
        command: &'a str,
        /// The update's property data, every chunk joined (a `"notify"` carries none: get the
        /// resource again).
        data: &'a [u8],
    },
    /// The device ended a subscription.
    SubscriptionEnded {
        /// MUID of the device that ended it.
        muid: Muid,
        /// The resource no longer subscribed to.
        resource: &'a str,
    },
    /// A device ended a property request early (a notify), or sent a reply's chunks out of
    /// order: the request's slot is free again. A request refused with a NAK is reported
    /// as [`InitiatorEvent::Nak`] instead.
    PropertyAborted {
        /// MUID of the device that ended or refused the request.
        muid: Muid,
        /// The request ID the request was sent with.
        request_id: u8,
    },
    /// A device's process inquiry features.
    ProcessCapabilities {
        /// MUID of the device that answered.
        muid: Muid,
        /// Its [`super::process`] bits.
        features: u8,
    },
    /// A MIDI message report begins: the MIDI messages that follow (on the ordinary MIDI
    /// input) are the device's state, up to [`InitiatorEvent::MidiReportEnd`]. Feed them
    /// to a [`crate::state::MidiState`] to mirror it.
    MidiReportBegin {
        /// MUID of the device reporting.
        muid: Muid,
        /// The channel, or the function block for every channel, the report covers.
        address: Address,
        /// What the report holds: the request cut down to what the device supports
        /// (`data_control` is 0).
        selection: ReportSelection,
    },
    /// The report that began with [`InitiatorEvent::MidiReportBegin`] is over.
    MidiReportEnd {
        /// MUID of the device that reported.
        muid: Muid,
        /// The address the report covered.
        address: Address,
    },
    /// A device's endpoint information (status 0: its product instance ID).
    Endpoint {
        /// MUID of the device that answered.
        muid: Muid,
        /// Which information `data` is; 0 is the product instance ID.
        status: u8,
        /// The information, 7-bit bytes.
        data: &'a [u8],
    },
    /// A device acknowledged something.
    Ack {
        /// MUID of the device that acknowledged.
        muid: Muid,
        /// The message type acknowledged and the ACK's status fields.
        status: Status<'a>,
    },
    /// A device refused something.
    Nak {
        /// MUID of the device that refused.
        muid: Muid,
        /// The message type refused and why; a refused property request has been freed.
        status: Status<'a>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotKind {
    Get,
    Set,
    Subscribe,
    Unsubscribe,
    /// An update from a device, being reassembled.
    Update,
}

#[derive(Debug, Clone)]
struct Slot {
    active: bool,
    muid: Muid,
    request_id: u8,
    kind: SlotKind,
    resource: String,
    header: Vec<u8>,
    data: Vec<u8>,
    /// More data than the limit arrived: the reply reports 413.
    overflowed: bool,
    /// The order of the reply's (or update's) chunks.
    sequence: ChunkSequence,
}

/// What a chunk did to the reply or update it belongs to.
enum Collected {
    /// More chunks are due.
    Partial,
    /// That was the last chunk: the header and data are whole.
    Complete,
    /// The chunk wasn't the one due. The slot is free again and the sender has been told
    /// (a NAK): data with a hole in it is never reported.
    OutOfSequence,
}

#[derive(Debug, Clone)]
struct Subscription {
    muid: Muid,
    id: String,
    resource: String,
}

/// The initiating side of a plugin's MIDI-CI. Feed it every SysEx message received
/// ([`handle`](Self::handle)) and send what it appends to `out`, split with
/// [`super::split`]. It can share a MUID with the plugin's [`super::Responder`]: feed both
/// through [`super::handle_both`], which gives each message to the side it is for.
///
/// Allocates in [`new`](Self::new) (its request slots and their buffers), when a new
/// device answers discovery, for profile lists, and for property data past the
/// reserved size.
#[derive(Debug, Clone)]
pub struct Initiator {
    muid: Muid,
    device: DeviceInfo,
    categories: u8,
    max_sysex: u32,
    peers: Vec<Peer>,
    slots: Vec<Slot>,
    subscriptions: Vec<Subscription>,
    next_request: u8,
    property_limit: usize,
    scratch: Vec<u8>,
}

impl Initiator {
    /// `muid` from [`Muid::from_random`] (the plugin's responder's, if it has one);
    /// `device` and `categories` (the [`super::category`] bits it supports) go in its
    /// discovery message.
    pub fn new(muid: Muid, device: DeviceInfo, categories: u8) -> Self {
        Self {
            muid,
            device,
            categories: categories & 0x7f,
            max_sysex: PROPERTY_MAX_SYSEX,
            peers: Vec::with_capacity(PEERS),
            slots: (0..SLOTS)
                .map(|_| Slot {
                    active: false,
                    muid: Muid::BROADCAST,
                    request_id: 0,
                    kind: SlotKind::Get,
                    resource: String::with_capacity(64),
                    header: Vec::with_capacity(256),
                    data: Vec::with_capacity(DEFAULT_PROPERTY_LIMIT),
                    overflowed: false,
                    sequence: ChunkSequence::default(),
                })
                .collect(),
            subscriptions: Vec::with_capacity(SUBSCRIPTIONS),
            next_request: 0,
            property_limit: DEFAULT_PROPERTY_LIMIT,
            scratch: Vec::with_capacity(512),
        }
    }

    /// The most property data reassembled per reply or subscription update (16 KiB by
    /// default). A longer reply is reported with status 413; a longer update is answered
    /// with 413 and dropped.
    pub fn with_property_limit(mut self, bytes: usize) -> Self {
        self.property_limit = bytes;
        self
    }

    /// The largest SysEx message this initiator takes (4096 by default; MIDI-CI's minimum
    /// is 128), sent in its discovery so devices size their replies' chunks to it.
    pub fn with_max_sysex(mut self, bytes: u32) -> Self {
        self.max_sysex = bytes.max(MIN_MAX_SYSEX);
        self
    }

    /// This initiator's MUID.
    pub fn muid(&self) -> Muid {
        self.muid
    }

    /// Devices discovered, in the order they answered.
    pub fn peers(&self) -> &[Peer] {
        &self.peers
    }

    /// What is known about device `muid`, once it has answered discovery.
    pub fn peer(&self, muid: Muid) -> Option<&Peer> {
        self.peers.iter().find(|peer| peer.muid == muid)
    }

    /// Requests in flight to `muid` (property gets, sets, subscription changes).
    pub fn requests_in_flight(&self, muid: Muid) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.active && slot.muid == muid && slot.kind != SlotKind::Update)
            .count()
    }

    /// Subscriptions held with `muid`: `(resource, subscribe ID)`.
    pub fn subscriptions(&self, muid: Muid) -> impl Iterator<Item = (&str, &str)> {
        self.subscriptions
            .iter()
            .filter(move |sub| sub.muid == muid)
            .map(|sub| (sub.resource.as_str(), sub.id.as_str()))
    }

    /// Whether a subscription with `muid` under `subscribe_id` is held.
    pub(super) fn holds_subscription(&self, muid: Muid, subscribe_id: &str) -> bool {
        self.subscriptions
            .iter()
            .any(|sub| sub.muid == muid && sub.id == subscribe_id)
    }

    fn header(&self, address: Address, destination: Muid) -> Header {
        Header {
            address,
            version: VERSION,
            source: self.muid,
            destination,
        }
    }

    fn peer_mut(&mut self, muid: Muid) -> Option<&mut Peer> {
        self.peers.iter_mut().find(|peer| peer.muid == muid)
    }

    fn forget(&mut self, muid: Muid) -> bool {
        let before = self.peers.len();
        self.peers.retain(|peer| peer.muid != muid);
        self.subscriptions.retain(|sub| sub.muid != muid);
        for slot in &mut self.slots {
            if slot.muid == muid {
                slot.active = false;
            }
        }
        self.peers.len() < before
    }

    /// Handles one SysEx message. Answers (to subscription updates) are appended to
    /// `out`; the return value says what happened.
    pub fn handle<'a>(
        &'a mut self,
        sysex: &'a [u8],
        out: &mut Vec<u8>,
    ) -> Option<InitiatorEvent<'a>> {
        let (header, message) = parse(sysex).ok()?;
        let muid = header.source;
        if muid == self.muid {
            // Our own discovery echoed back is ignored; another device with our MUID is
            // a collision.
            return match message {
                Message::Discovery { device, .. } | Message::DiscoveryReply { device, .. }
                    if device != self.device =>
                {
                    Some(InitiatorEvent::MuidCollision)
                }
                _ => None,
            };
        }
        let to_us = header.destination == self.muid;
        if !(to_us || header.destination.is_broadcast()) {
            return None;
        }
        match message {
            Message::DiscoveryReply {
                device,
                categories,
                max_sysex,
                function_block,
                ..
            } if to_us => {
                let max_sysex = max_sysex.max(MIN_MAX_SYSEX);
                if let Some(peer) = self.peer_mut(muid) {
                    peer.device = device;
                    peer.categories = categories;
                    peer.max_sysex = max_sysex;
                    peer.function_block = function_block;
                } else if self.peers.len() < PEERS {
                    self.peers.push(Peer {
                        muid,
                        device,
                        categories,
                        max_sysex,
                        function_block,
                        simultaneous: None,
                        process_features: None,
                        product_instance_id: None,
                        profiles: Vec::new(),
                        resource_list: Vec::new(),
                        device_info: Vec::new(),
                    });
                } else {
                    return None;
                }
                Some(InitiatorEvent::Discovered { muid })
            }
            Message::InvalidateMuid { target } => {
                if target == self.muid {
                    Some(InitiatorEvent::MuidCollision)
                } else if self.forget(target) {
                    Some(InitiatorEvent::PeerLost { muid: target })
                } else {
                    None
                }
            }
            Message::ProfileInquiryReply { enabled, disabled } if to_us => {
                let address = header.address;
                let peer = self.peer_mut(muid)?;
                peer.profiles.retain(|entry| entry.address != address);
                for (list, on) in [(enabled, true), (disabled, false)] {
                    for profile in list.iter() {
                        peer.set_profile(address, profile, Some(on));
                    }
                }
                Some(InitiatorEvent::Profiles {
                    muid,
                    address,
                    enabled,
                    disabled,
                })
            }
            Message::ProfileEnabled { profile, .. }
            | Message::ProfileDisabled { profile, .. }
            | Message::ProfileAdded { profile }
            | Message::ProfileRemoved { profile } => {
                let enabled = match message {
                    Message::ProfileEnabled { .. } => Some(true),
                    Message::ProfileDisabled { .. } | Message::ProfileAdded { .. } => Some(false),
                    _ => None,
                };
                let address = header.address;
                self.peer_mut(muid)?.set_profile(address, profile, enabled);
                Some(InitiatorEvent::ProfileChanged {
                    muid,
                    address,
                    profile,
                    enabled,
                })
            }
            Message::ProfileDetailsReply {
                profile,
                target,
                data,
            } if to_us => Some(InitiatorEvent::ProfileDetails {
                muid,
                address: header.address,
                profile,
                target,
                data,
            }),
            Message::PropertyCapabilitiesReply { simultaneous, .. } if to_us => {
                self.peer_mut(muid)?.simultaneous = Some(simultaneous.max(1));
                Some(InitiatorEvent::PropertyCapabilities { muid, simultaneous })
            }
            Message::ProcessInquiryReply { features } if to_us => {
                if let Some(peer) = self.peer_mut(muid) {
                    peer.process_features = Some(features);
                }
                Some(InitiatorEvent::ProcessCapabilities { muid, features })
            }
            Message::MidiReportReply(selection) if to_us => Some(InitiatorEvent::MidiReportBegin {
                muid,
                address: header.address,
                selection,
            }),
            Message::MidiReportEnd if to_us => Some(InitiatorEvent::MidiReportEnd {
                muid,
                address: header.address,
            }),
            Message::EndpointReply { status, data } if to_us => {
                if status == 0
                    && let Some(peer) = self.peer_mut(muid)
                {
                    peer.product_instance_id = Some(data.iter().map(|&b| char::from(b)).collect());
                }
                Some(InitiatorEvent::Endpoint { muid, status, data })
            }
            Message::Ack(status) if to_us => Some(InitiatorEvent::Ack { muid, status }),
            Message::Nak(status) if to_us => {
                // A NAK of a property request names its request ID in the details.
                if matches!(status.original, 0x34 | 0x36 | 0x38) {
                    let request_id = status.details[0];
                    if let Some(slot) = self.request_index(muid, request_id) {
                        self.slots[slot].active = false;
                    }
                }
                Some(InitiatorEvent::Nak { muid, status })
            }
            Message::PropertyNotify(property) if to_us => {
                // The device gives up on its answer to a request of ours, or on an update
                // it was sending.
                let slot = self
                    .request_index(muid, property.request_id)
                    .or_else(|| self.slot_index(muid, property.request_id, SlotKind::Update))?;
                self.slots[slot].active = false;
                Some(InitiatorEvent::PropertyAborted {
                    muid,
                    request_id: property.request_id,
                })
            }
            Message::PropertyGetReply(property) if to_us => {
                let index = self.slot_index(muid, property.request_id, SlotKind::Get)?;
                match self.collect(index, header, &message, out) {
                    Collected::Partial => return None,
                    Collected::Complete => {}
                    Collected::OutOfSequence => {
                        return Some(InitiatorEvent::PropertyAborted {
                            muid,
                            request_id: property.request_id,
                        });
                    }
                }
                let slot = &mut self.slots[index];
                slot.active = false;
                let status = if slot.overflowed {
                    PropertyStatus::TOO_LARGE.code()
                } else {
                    reply_status(&slot.header)
                };
                // Keep the resources every device has.
                if status == PropertyStatus::OK.code() {
                    let (resource, data) = (slot.resource.as_str(), &slot.data);
                    if let Some(peer) = self.peers.iter_mut().find(|peer| peer.muid == muid) {
                        if resource == RESOURCE_LIST {
                            peer.resource_list.clone_from(data);
                        } else if resource == DEVICE_INFO {
                            peer.device_info.clone_from(data);
                        }
                    }
                }
                let slot = &self.slots[index];
                Some(InitiatorEvent::GetReply(PropertyReply {
                    muid,
                    request_id: slot.request_id,
                    resource: &slot.resource,
                    status,
                    header: &slot.header,
                    data: &slot.data,
                }))
            }
            Message::PropertySetReply(property) if to_us => {
                let index = self.slot_index(muid, property.request_id, SlotKind::Set)?;
                self.slots[index].active = false;
                Some(InitiatorEvent::SetReply {
                    muid,
                    request_id: property.request_id,
                    status: reply_status(property.header),
                })
            }
            Message::PropertySubscribeReply(property) if to_us => {
                let index = self.slots.iter().position(|slot| {
                    slot.active
                        && slot.muid == muid
                        && slot.request_id == property.request_id
                        && matches!(slot.kind, SlotKind::Subscribe | SlotKind::Unsubscribe)
                })?;
                let slot = &mut self.slots[index];
                slot.active = false;
                let status = reply_status(property.header);
                if slot.kind == SlotKind::Unsubscribe {
                    return None;
                }
                let subscribe_id = json::string(property.header, "subscribeId");
                if status == PropertyStatus::OK.code()
                    && let Some(id) = subscribe_id
                {
                    // `subscribe` sent the request only with room for its answer.
                    let resource = self.slots[index].resource.clone();
                    self.subscriptions
                        .retain(|sub| !(sub.muid == muid && sub.resource == resource));
                    self.subscriptions.push(Subscription {
                        muid,
                        id: id.to_string(),
                        resource,
                    });
                }
                Some(InitiatorEvent::Subscribed {
                    muid,
                    request_id: property.request_id,
                    status,
                    subscribe_id,
                })
            }
            Message::PropertySubscribe(property) if to_us => {
                self.update(header, &message, property, out)
            }
            _ => None,
        }
    }

    fn slot_index(&self, muid: Muid, request_id: u8, kind: SlotKind) -> Option<usize> {
        self.slots.iter().position(|slot| {
            slot.active && slot.muid == muid && slot.request_id == request_id && slot.kind == kind
        })
    }

    /// The slot of this side's own request `request_id` to `muid`. An update the device is
    /// sending may carry the same ID (it numbers its own requests), and isn't this.
    fn request_index(&self, muid: Muid, request_id: u8) -> Option<usize> {
        self.slots.iter().position(|slot| {
            slot.active
                && slot.muid == muid
                && slot.request_id == request_id
                && slot.kind != SlotKind::Update
        })
    }

    /// Adds one chunk (`message`, a property message from `header.source`) to a slot. A
    /// chunk out of order frees the slot and is answered with a NAK naming the request.
    fn collect(
        &mut self,
        index: usize,
        header: Header,
        message: &Message<'_>,
        out: &mut Vec<u8>,
    ) -> Collected {
        let (Message::PropertyGetReply(property) | Message::PropertySubscribe(property)) = message
        else {
            return Collected::Partial;
        };
        let limit = self.property_limit;
        let slot = &mut self.slots[index];
        match slot.sequence.accept(property) {
            Arrival::First => {
                slot.header.clear();
                slot.header.extend_from_slice(property.header);
                slot.data.clear();
                slot.overflowed = false;
            }
            Arrival::Next => {}
            Arrival::OutOfSequence => {
                slot.active = false;
                encode_fixed(
                    self.header(header.address, header.source),
                    &Message::Nak(Status {
                        original: message.kind(),
                        code: status::CHUNKS_OUT_OF_SEQUENCE,
                        details: [property.request_id, 0, 0, 0, 0],
                        ..Status::default()
                    }),
                    out,
                );
                return Collected::OutOfSequence;
            }
        }
        // Once a chunk doesn't fit, nothing after it is kept: what is held stays the start
        // of the data, never a splice of it.
        if slot.overflowed || slot.data.len() + property.data.len() > limit {
            slot.overflowed = true;
        } else {
            slot.data.extend_from_slice(property.data);
        }
        if is_last(property) {
            Collected::Complete
        } else {
            Collected::Partial
        }
    }

    /// A subscription update (or end) from a device: reassembled, answered, reported.
    fn update<'a>(
        &'a mut self,
        header: Header,
        message: &Message<'_>,
        property: Property<'a>,
        out: &mut Vec<u8>,
    ) -> Option<InitiatorEvent<'a>> {
        let muid = header.source;
        let index = match self.slot_index(muid, property.request_id, SlotKind::Update) {
            Some(index) => index,
            None => {
                // Requests (start, end) from devices subscribing to us are the responder's.
                let command = json::string(property.header, "command")?;
                if command == "start" {
                    return None;
                }
                let id = json::string(property.header, "subscribeId")?;
                let resource = self
                    .subscriptions
                    .iter()
                    .find(|sub| sub.muid == muid && sub.id == id)?
                    .resource
                    .clone();
                // A peer that never finishes its updates can't take every slot: past its
                // share, its unfinished updates are dropped for the new one.
                let updates = |slots: &[Slot], peer: Option<Muid>| {
                    slots
                        .iter()
                        .filter(|slot| {
                            slot.active
                                && slot.kind == SlotKind::Update
                                && peer.is_none_or(|peer| slot.muid == peer)
                        })
                        .count()
                };
                if updates(&self.slots, Some(muid)) >= UPDATE_SLOTS_PER_PEER {
                    for slot in &mut self.slots {
                        if slot.active && slot.kind == SlotKind::Update && slot.muid == muid {
                            slot.active = false;
                        }
                    }
                }
                if updates(&self.slots, None) >= UPDATE_SLOTS {
                    return None;
                }
                let index = self.slots.iter().position(|slot| !slot.active)?;
                let slot = &mut self.slots[index];
                slot.active = true;
                slot.muid = muid;
                slot.request_id = property.request_id;
                slot.kind = SlotKind::Update;
                slot.resource = resource;
                slot.sequence = ChunkSequence::default();
                index
            }
        };
        if !matches!(
            self.collect(index, header, message, out),
            Collected::Complete
        ) {
            return None;
        }
        self.slots[index].active = false;
        let slot = &self.slots[index];
        let command = json::string(&slot.header, "command").unwrap_or("");
        let ended = command == "end";
        // Data cut short is never reported as the resource's value; an end carries none.
        let too_large = slot.overflowed && !ended;
        // Every update gets a reply; it has no data, so it is chunk 1 of 1.
        encode_fixed(
            self.header(header.address, muid),
            &Message::PropertySubscribeReply(Property {
                request_id: property.request_id,
                header: if too_large {
                    br#"{"status":413}"#
                } else {
                    br#"{"status":200}"#
                },
                chunks: 1,
                chunk: 1,
                data: &[],
            }),
            out,
        );
        if too_large {
            return None;
        }
        if ended {
            let resource = &slot.resource;
            self.subscriptions
                .retain(|sub| !(sub.muid == muid && sub.resource == *resource));
            return Some(InitiatorEvent::SubscriptionEnded {
                muid,
                resource: &self.slots[index].resource,
            });
        }
        Some(InitiatorEvent::SubscriptionUpdate {
            muid,
            resource: &slot.resource,
            command,
            data: &slot.data,
        })
    }
}

/// The status in a reply header (200 when it has none).
fn reply_status(header: &[u8]) -> u16 {
    json::number(header, "status").map_or(PropertyStatus::OK.code(), |status| {
        status.min(u32::from(u16::MAX)) as u16
    })
}
