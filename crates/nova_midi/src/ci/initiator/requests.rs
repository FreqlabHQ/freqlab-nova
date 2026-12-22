//! What the initiator sends: discovery and the inquiries and property requests it makes.

use super::super::chunks::{ChunkSequence, send_chunked};
use super::super::{
    Address, DEFAULT_MAX_SYSEX, Message, Muid, Profile, Property, encode, encode_fixed, json,
};
use super::{ABORT_STATUS, Initiator, SLOTS, SUBSCRIPTIONS, SlotKind};
use crate::state::ReportSelection;

impl Initiator {
    /// Asks every device who's there (a broadcast discovery). Answers arrive as
    /// [`InitiatorEvent::Discovered`](super::InitiatorEvent::Discovered).
    pub fn discover(&self, out: &mut Vec<u8>) {
        encode_fixed(
            self.header(Address::FunctionBlock, Muid::BROADCAST),
            &Message::Discovery {
                device: self.device,
                categories: self.categories,
                max_sysex: self.max_sysex,
                output_path: 0,
            },
            out,
        );
    }

    /// Takes a new MUID (after
    /// [`InitiatorEvent::MuidCollision`](super::InitiatorEvent::MuidCollision)): tells
    /// every device the old one is gone, forgets them all, and discovers again.
    pub fn set_muid(&mut self, muid: Muid, out: &mut Vec<u8>) {
        encode_fixed(
            self.header(Address::FunctionBlock, Muid::BROADCAST),
            &Message::InvalidateMuid { target: self.muid },
            out,
        );
        self.muid = muid;
        self.peers.clear();
        self.subscriptions.clear();
        for slot in &mut self.slots {
            slot.active = false;
        }
        self.discover(out);
    }

    /// Asks `muid` which profiles it has at `address`.
    pub fn inquire_profiles(&self, muid: Muid, address: Address, out: &mut Vec<u8>) {
        encode_fixed(self.header(address, muid), &Message::ProfileInquiry, out);
    }

    /// Asks `muid` to switch `profile` on (over `channels` channels; 0 for the address's
    /// own extent) or off at `address`. Its report arrives as
    /// [`InitiatorEvent::ProfileChanged`](super::InitiatorEvent::ProfileChanged).
    pub fn set_profile(
        &self,
        muid: Muid,
        address: Address,
        profile: Profile,
        on: bool,
        channels: u16,
        out: &mut Vec<u8>,
    ) {
        let message = if on {
            Message::ProfileOn { profile, channels }
        } else {
            Message::ProfileOff { profile }
        };
        encode_fixed(self.header(address, muid), &message, out);
    }

    /// Asks `muid` for details of `profile` (`target` 0x00–0x3F registered, 0x40–0x7F
    /// profile specific).
    pub fn inquire_profile_details(
        &self,
        muid: Muid,
        address: Address,
        profile: Profile,
        target: u8,
        out: &mut Vec<u8>,
    ) {
        encode_fixed(
            self.header(address, muid),
            &Message::ProfileDetails { profile, target },
            out,
        );
    }

    /// Asks `muid` how many property requests it takes at once.
    pub fn inquire_property_capabilities(&self, muid: Muid, out: &mut Vec<u8>) {
        encode_fixed(
            self.header(Address::FunctionBlock, muid),
            &Message::PropertyCapabilities {
                simultaneous: SLOTS as u8,
                major: 0,
                minor: 2,
            },
            out,
        );
    }

    /// Asks `muid` which process inquiry features it has.
    pub fn inquire_process(&self, muid: Muid, out: &mut Vec<u8>) {
        encode_fixed(
            self.header(Address::FunctionBlock, muid),
            &Message::ProcessInquiry,
            out,
        );
    }

    /// Asks `muid` for a MIDI message report at `address` (a channel, or the function
    /// block for every channel and system messages).
    pub fn request_midi_report(
        &self,
        muid: Muid,
        address: Address,
        selection: ReportSelection,
        out: &mut Vec<u8>,
    ) {
        encode_fixed(
            self.header(address, muid),
            &Message::MidiReport(selection),
            out,
        );
    }

    /// Asks `muid` for its product instance ID (endpoint inquiry, status 0).
    pub fn inquire_endpoint(&self, muid: Muid, out: &mut Vec<u8>) {
        encode_fixed(
            self.header(Address::FunctionBlock, muid),
            &Message::EndpointInquiry { status: 0 },
            out,
        );
    }

    /// A free slot and request ID for a request to `muid`, unless every slot is busy or
    /// `muid` takes no more at once.
    fn open_slot(&mut self, muid: Muid, kind: SlotKind, resource: &str) -> Option<usize> {
        let limit = self
            .peer(muid)
            .and_then(|peer| peer.simultaneous)
            .map_or(usize::MAX, usize::from)
            .max(1);
        if self.requests_in_flight(muid) >= limit {
            return None;
        }
        let index = self.slots.iter().position(|slot| !slot.active)?;
        // A 7-bit request ID no request to that device is using.
        let mut request_id = self.next_request;
        for _ in 0..128 {
            request_id = (request_id + 1) & 0x7f;
            if !self
                .slots
                .iter()
                .any(|slot| slot.active && slot.muid == muid && slot.request_id == request_id)
            {
                break;
            }
        }
        self.next_request = request_id;
        let slot = &mut self.slots[index];
        slot.active = true;
        slot.muid = muid;
        slot.request_id = request_id;
        slot.kind = kind;
        slot.resource.clear();
        slot.resource.push_str(resource);
        slot.header.clear();
        slot.data.clear();
        slot.overflowed = false;
        slot.sequence = ChunkSequence::default();
        Some(index)
    }

    /// Asks `muid` for property `resource` (`"ResourceList"`, `"DeviceInfo"`, or one its
    /// resource list names). Returns the request ID the
    /// [`InitiatorEvent::GetReply`](super::InitiatorEvent::GetReply) will carry, or `None`
    /// when too many requests are in flight.
    pub fn get(&mut self, muid: Muid, resource: &str, out: &mut Vec<u8>) -> Option<u8> {
        let index = self.open_slot(muid, SlotKind::Get, resource)?;
        let request_id = self.slots[index].request_id;
        self.scratch.clear();
        json::object(&mut self.scratch, &[("resource", resource)]);
        let sent = encode(
            self.header(Address::FunctionBlock, muid),
            &Message::PropertyGet(Property {
                request_id,
                header: &self.scratch,
                ..Property::default()
            }),
            out,
        );
        self.sent_or_free(index, sent.is_ok())
    }

    /// Sets property `resource` on `muid` to `data` (JSON, 7-bit), split into chunks the
    /// device's largest SysEx message holds. Returns the request ID the
    /// [`InitiatorEvent::SetReply`](super::InitiatorEvent::SetReply) will carry.
    pub fn set(
        &mut self,
        muid: Muid,
        resource: &str,
        data: &[u8],
        out: &mut Vec<u8>,
    ) -> Option<u8> {
        let index = self.open_slot(muid, SlotKind::Set, resource)?;
        let request_id = self.slots[index].request_id;
        self.scratch.clear();
        json::object(&mut self.scratch, &[("resource", resource)]);
        let max_sysex = self
            .peer(muid)
            .map_or(DEFAULT_MAX_SYSEX, |peer| peer.max_sysex);
        let header = self.header(Address::FunctionBlock, muid);
        let sent = send_chunked(
            header,
            request_id,
            Message::PropertySet,
            &self.scratch,
            data,
            max_sysex,
            out,
        );
        self.sent_or_free(index, sent)
    }

    /// Subscribes to `muid`'s property `resource`: updates arrive as
    /// [`InitiatorEvent::SubscriptionUpdate`](super::InitiatorEvent::SubscriptionUpdate)
    /// once [`InitiatorEvent::Subscribed`](super::InitiatorEvent::Subscribed) says it took.
    /// `None`, with nothing sent, when too many requests are in flight or sixteen
    /// subscriptions are held or asked for (subscribing again to a resource takes no new
    /// place).
    pub fn subscribe(&mut self, muid: Muid, resource: &str, out: &mut Vec<u8>) -> Option<u8> {
        let held = |muid: Muid, resource: &str| {
            self.subscriptions
                .iter()
                .any(|sub| sub.muid == muid && sub.resource == resource)
        };
        let asked_for = self
            .slots
            .iter()
            .filter(|slot| {
                slot.active && slot.kind == SlotKind::Subscribe && !held(slot.muid, &slot.resource)
            })
            .count();
        if !held(muid, resource) && self.subscriptions.len() + asked_for >= SUBSCRIPTIONS {
            return None;
        }
        let index = self.open_slot(muid, SlotKind::Subscribe, resource)?;
        let request_id = self.slots[index].request_id;
        self.scratch.clear();
        json::object(
            &mut self.scratch,
            &[("command", "start"), ("resource", resource)],
        );
        let sent = encode(
            self.header(Address::FunctionBlock, muid),
            &Message::PropertySubscribe(Property {
                request_id,
                header: &self.scratch,
                chunks: 1,
                chunk: 1,
                data: &[],
            }),
            out,
        );
        self.sent_or_free(index, sent.is_ok())
    }

    /// Ends the subscription to `muid`'s `resource`. It's forgotten here at once; returns
    /// false if there was none (or no slot to send the request from).
    pub fn unsubscribe(&mut self, muid: Muid, resource: &str, out: &mut Vec<u8>) -> bool {
        let Some(at) = self
            .subscriptions
            .iter()
            .position(|sub| sub.muid == muid && sub.resource == resource)
        else {
            return false;
        };
        let Some(index) = self.open_slot(muid, SlotKind::Unsubscribe, resource) else {
            return false;
        };
        let subscription = self.subscriptions.remove(at);
        let request_id = self.slots[index].request_id;
        self.scratch.clear();
        json::object(
            &mut self.scratch,
            &[("command", "end"), ("subscribeId", &subscription.id)],
        );
        let sent = encode(
            self.header(Address::FunctionBlock, muid),
            &Message::PropertySubscribe(Property {
                request_id,
                header: &self.scratch,
                chunks: 1,
                chunk: 1,
                data: &[],
            }),
            out,
        );
        self.sent_or_free(index, sent.is_ok()).is_some()
    }

    /// Gives up on request `request_id` to `muid`, telling the device (a notify with
    /// status 144). False if no such request is in flight.
    pub fn abort(&mut self, muid: Muid, request_id: u8, out: &mut Vec<u8>) -> bool {
        let Some(index) = self.request_index(muid, request_id) else {
            return false;
        };
        self.slots[index].active = false;
        self.scratch.clear();
        self.scratch.extend_from_slice(b"{\"status\":");
        self.scratch.extend_from_slice(ABORT_STATUS.as_bytes());
        self.scratch.push(b'}');
        encode_fixed(
            self.header(Address::FunctionBlock, muid),
            &Message::PropertyNotify(Property {
                request_id,
                header: &self.scratch,
                chunks: 1,
                chunk: 1,
                data: &[],
            }),
            out,
        );
        true
    }

    fn sent_or_free(&mut self, index: usize, sent: bool) -> Option<u8> {
        let slot = &mut self.slots[index];
        if !sent {
            slot.active = false;
            return None;
        }
        Some(slot.request_id)
    }
}
