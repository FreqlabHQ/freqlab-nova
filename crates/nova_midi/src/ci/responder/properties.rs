//! The responder's property exchange: gets and sets of the plugin's resources, the two
//! resources every device answers itself, and subscriptions.

use super::super::chunks::{Arrival, ChunkSequence, is_last, send_chunked};
use super::super::{
    Address, DeviceInfo, Header, Message, Muid, Property, encode_fixed, json, status,
};
use super::{PropertyRequest, Responder, ResponderEvent};

/// How a property exchange request ended, as the HTTP-style status MIDI-CI property
/// replies carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PropertyStatus(u16);

impl PropertyStatus {
    /// 200: done.
    pub const OK: Self = Self(200);
    /// 400: the request's data can't be used.
    pub const BAD_REQUEST: Self = Self(400);
    /// 404: no such resource.
    pub const NOT_FOUND: Self = Self(404);
    /// 405: the resource can't be set.
    pub const NOT_ALLOWED: Self = Self(405);
    /// 413: the data is larger than the device takes.
    pub const TOO_LARGE: Self = Self(413);
    /// 500: the device failed to answer.
    pub const INTERNAL_ERROR: Self = Self(500);

    /// The status as the number a reply carries.
    pub const fn code(self) -> u16 {
        self.0
    }
}

impl std::fmt::Display for PropertyStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MIDI-CI property status {}", self.0)
    }
}

impl std::error::Error for PropertyStatus {}

/// Most subscriptions one device may hold.
const SUBSCRIPTIONS_PER_SOURCE: usize = 8;
/// Most subscriptions held at once.
const SUBSCRIPTIONS: usize = 32;
/// Largest property data this responder reassembles from a multi-chunk set.
const MAX_SET_BYTES: usize = 16 * 1024;
/// The largest SysEx message this responder takes once property exchange is on.
const MAX_SYSEX: u32 = 4096;
/// The resources every property-exchange device answers.
const RESOURCE_LIST: &str = "ResourceList";
const DEVICE_INFO: &str = "DeviceInfo";

/// A device's subscription to one of the plugin's resources.
#[derive(Debug, Clone, Copy)]
struct Subscription {
    subscriber: Muid,
    address: Address,
    id: u16,
    resource: &'static str,
}

/// Who is sending a set, and under which request ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SetSender {
    muid: Muid,
    request_id: u8,
}

/// A multi-chunk set being received.
#[derive(Debug, Clone, Default)]
struct IncomingSet {
    /// `None` while no set is under way.
    sender: Option<SetSender>,
    sequence: ChunkSequence,
    resource: String,
    data: Vec<u8>,
}

/// The names a device gives beside its IDs in the `DeviceInfo` resource
/// ([`Responder::with_device_names`]). Any text: it is escaped to 7-bit JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeviceNames<'a> {
    /// Who makes the plugin.
    pub manufacturer: &'a str,
    /// The product family it belongs to.
    pub family: &'a str,
    /// The plugin's name.
    pub model: &'a str,
    /// Its version, in whatever form the maker writes it.
    pub version: &'a str,
}

/// The responder's property-exchange state.
#[derive(Debug, Clone, Default)]
pub(super) struct PropertyExchange {
    /// The plugin's own property resources (empty: no property exchange).
    resources: Vec<&'static str>,
    /// The name fields of `DeviceInfo`, as the JSON that follows its ID fields.
    device_names: Vec<u8>,
    subscriptions: Vec<Subscription>,
    /// The subscription ID given out last.
    last_subscription: u16,
    /// The request ID of the last update this responder sent.
    last_request: u8,
    incoming: IncomingSet,
}

impl PropertyExchange {
    pub(super) fn is_on(&self) -> bool {
        !self.resources.is_empty()
    }

    /// Drops what was held for a device that is gone.
    pub(super) fn forget(&mut self, muid: Muid) {
        self.subscriptions
            .retain(|subscription| subscription.subscriber != muid);
        if self
            .incoming
            .sender
            .is_some_and(|sender| sender.muid == muid)
        {
            self.incoming.sender = None;
        }
    }

    /// The plugin's resource called `name`.
    fn resource(&self, name: &str) -> Option<&'static str> {
        self.resources
            .iter()
            .copied()
            .find(|resource| *resource == name)
    }

    /// A subscription ID no subscription holds (IDs start at 1 and wrap).
    fn next_subscription_id(&mut self) -> u16 {
        loop {
            self.last_subscription = self.last_subscription.wrapping_add(1).max(1);
            let candidate = self.last_subscription;
            if !self
                .subscriptions
                .iter()
                .any(|subscription| subscription.id == candidate)
            {
                return candidate;
            }
        }
    }
}

/// The number in a subscribe ID this responder gave out (`sub<number>`).
fn subscription_number(subscribe_id: &str) -> Option<u16> {
    subscribe_id.strip_prefix("sub")?.parse().ok()
}

impl Responder {
    /// Whether this responder gave `subscriber` a subscription under `subscribe_id` that
    /// still stands.
    pub(in crate::ci) fn issued_subscription(&self, subscriber: Muid, subscribe_id: &str) -> bool {
        let number = subscription_number(subscribe_id);
        number.is_some()
            && self.properties.subscriptions.iter().any(|subscription| {
                subscription.subscriber == subscriber && Some(subscription.id) == number
            })
    }

    /// Turns on property exchange with the plugin's own `resources` (names, as in a
    /// `ResourceList`), besides `ResourceList` and `DeviceInfo`. Data is JSON in 7-bit
    /// ASCII (escape anything else as `\uXXXX`). Give `DeviceInfo` its names with
    /// [`with_device_names`](Self::with_device_names).
    pub fn with_properties(mut self, resources: &[&'static str]) -> Self {
        self.properties.resources = resources.to_vec();
        self.properties.subscriptions.reserve(SUBSCRIPTIONS);
        self.properties.incoming.resource.reserve(64);
        self.properties.incoming.data.reserve(MAX_SET_BYTES);
        self.max_sysex = MAX_SYSEX;
        self.scratch.reserve(256);
        self
    }

    /// The manufacturer, family, model and version names the `DeviceInfo` resource
    /// carries (every property-exchange device has to give them; they are empty until
    /// set).
    pub fn with_device_names(mut self, names: DeviceNames<'_>) -> Self {
        let json = &mut self.properties.device_names;
        json.clear();
        for (key, name) in [
            ("manufacturer", names.manufacturer),
            ("family", names.family),
            ("model", names.model),
            ("version", names.version),
        ] {
            json.extend_from_slice(b",\"");
            json.extend_from_slice(key.as_bytes());
            json.extend_from_slice(b"\":\"");
            json::escape(json, name);
            json.push(b'"');
        }
        self.scratch.reserve(128 + json.len());
        self
    }

    fn request(&self, header: Header, request_id: u8) -> PropertyRequest {
        PropertyRequest {
            source: header.source,
            address: header.address,
            request_id,
            max_sysex: self.max_sysex_of(header.source),
        }
    }

    /// A get: answered here for `ResourceList` and `DeviceInfo`, handed to the plugin for
    /// its own resources, 404 for anything else.
    pub(super) fn get(
        &mut self,
        header: Header,
        property: Property<'_>,
        out: &mut Vec<u8>,
    ) -> Option<ResponderEvent<'_>> {
        let request = self.request(header, property.request_id);
        match json::string(property.header, "resource").unwrap_or("") {
            RESOURCE_LIST => {
                self.scratch.clear();
                resource_list_json(&self.properties.resources, &mut self.scratch);
                self.reply_get(request, PropertyStatus::OK, &self.scratch, out);
                None
            }
            DEVICE_INFO => {
                self.scratch.clear();
                device_info_json(
                    self.device,
                    &self.properties.device_names,
                    &mut self.scratch,
                );
                self.reply_get(request, PropertyStatus::OK, &self.scratch, out);
                None
            }
            name => match self.properties.resource(name) {
                Some(resource) => Some(ResponderEvent::PropertyGet { request, resource }),
                None => {
                    self.reply_get(request, PropertyStatus::NOT_FOUND, &[], out);
                    None
                }
            },
        }
    }

    /// One chunk of a set (`message`, as received): the event once every chunk is in.
    pub(super) fn set(
        &mut self,
        header: Header,
        message: &Message<'_>,
        property: Property<'_>,
        out: &mut Vec<u8>,
    ) -> Option<ResponderEvent<'_>> {
        let request = self.request(header, property.request_id);
        let sender = SetSender {
            muid: header.source,
            request_id: property.request_id,
        };
        if property.chunk <= 1 {
            // A new set: its header names the resource.
            let name = json::string(property.header, "resource").unwrap_or("");
            let Some(resource) = self.properties.resource(name) else {
                self.reply_set(request, PropertyStatus::NOT_FOUND, out);
                return None;
            };
            let incoming = &mut self.properties.incoming;
            incoming.sender = Some(sender);
            incoming.resource.clear();
            incoming.resource.push_str(resource);
            incoming.data.clear();
        } else if self.properties.incoming.sender != Some(sender) {
            // A later chunk of a set this responder didn't see begin.
            self.reply_set(request, PropertyStatus::BAD_REQUEST, out);
            return None;
        }
        if self.properties.incoming.sequence.accept(&property) == Arrival::OutOfSequence {
            // A chunk was lost or repeated: the data can't be put together, so the set is
            // dropped whole and the sender told why.
            self.properties.incoming.sender = None;
            let code = status::CHUNKS_OUT_OF_SEQUENCE;
            let details = [property.request_id, 0, 0, 0, 0];
            self.nak(header.address, header.source, message, code, details, out);
            return None;
        }
        if self.properties.incoming.data.len() + property.data.len() > MAX_SET_BYTES {
            self.properties.incoming.sender = None;
            self.reply_set(request, PropertyStatus::TOO_LARGE, out);
            return None;
        }
        let incoming = &mut self.properties.incoming;
        incoming.data.extend_from_slice(property.data);
        if !is_last(&property) {
            return None;
        }
        incoming.sender = None;
        Some(ResponderEvent::PropertySet {
            request,
            resource: &incoming.resource,
            data: &incoming.data,
        })
    }

    /// A subscription starting or ending, from the device it is with. Updates are for
    /// subscribers; this responder subscribes to nothing, so any other command is ignored.
    pub(super) fn subscribe(&mut self, header: Header, property: Property<'_>, out: &mut Vec<u8>) {
        let request = self.request(header, property.request_id);
        let refuse = |status, out: &mut Vec<u8>| {
            self.reply_subscribe(request, status_header(status, &mut [0; 16]), out);
        };
        match json::string(property.header, "command") {
            Some("start") => {
                let name = json::string(property.header, "resource").unwrap_or("");
                let Some(resource) = self.properties.resource(name) else {
                    return refuse(PropertyStatus::NOT_FOUND, out);
                };
                let subscriptions = &self.properties.subscriptions;
                let from_source = || {
                    subscriptions
                        .iter()
                        .filter(|subscription| subscription.subscriber == header.source)
                };
                // The same device subscribing to the same resource again keeps its ID.
                let existing = from_source()
                    .find(|subscription| subscription.resource == resource)
                    .map(|subscription| subscription.id);
                let id = match existing {
                    Some(id) => id,
                    None => {
                        if subscriptions.len() == SUBSCRIPTIONS
                            || from_source().count() >= SUBSCRIPTIONS_PER_SOURCE
                        {
                            return refuse(PropertyStatus::NOT_ALLOWED, out);
                        }
                        let id = self.properties.next_subscription_id();
                        self.properties.subscriptions.push(Subscription {
                            subscriber: header.source,
                            address: header.address,
                            id,
                            resource,
                        });
                        id
                    }
                };
                let mut buffer = [0_u8; 48];
                let reply = subscribe_header(SubscribeHeader::Accepted, id, &mut buffer);
                self.reply_subscribe(request, reply, out);
            }
            Some("end") => {
                let id = json::string(property.header, "subscribeId").and_then(subscription_number);
                let subscriptions = &mut self.properties.subscriptions;
                let before = subscriptions.len();
                subscriptions.retain(|subscription| {
                    !(subscription.subscriber == header.source && Some(subscription.id) == id)
                });
                let status = if subscriptions.len() < before {
                    PropertyStatus::OK
                } else {
                    PropertyStatus::NOT_FOUND
                };
                self.reply_subscribe(request, status_header(status, &mut [0; 16]), out);
            }
            _ => {}
        }
    }

    /// Answers a property get with `status` and `data` (JSON, 7-bit ASCII), split into as
    /// many chunks as the requester's largest SysEx message needs. Appends the SysEx
    /// messages to `out`.
    pub fn reply_get(
        &self,
        request: PropertyRequest,
        status: PropertyStatus,
        data: &[u8],
        out: &mut Vec<u8>,
    ) {
        let reply = |status, data, out: &mut Vec<u8>| {
            let mut header = [0_u8; 16];
            send_chunked(
                self.header(request.address, request.source),
                request.request_id,
                Message::PropertyGetReply,
                status_header(status, &mut header),
                data,
                request.max_sysex,
                out,
            )
        };
        if !reply(status, data, out) {
            // Too large to send in 16383 chunks: say so instead.
            reply(PropertyStatus::TOO_LARGE, &[], out);
        }
    }

    /// Answers a property set with `status` ([`PropertyStatus::OK`] when applied).
    pub fn reply_set(&self, request: PropertyRequest, status: PropertyStatus, out: &mut Vec<u8>) {
        encode_fixed(
            self.header(request.address, request.source),
            &Message::PropertySetReply(Property {
                request_id: request.request_id,
                header: status_header(status, &mut [0; 16]),
                ..Property::default()
            }),
            out,
        );
    }

    /// `header` is one of this module's own: a status or subscription header of at most
    /// 64 bytes. The reply has no data, so it is chunk 1 of 1 (MIDI-CI 1.2 section 8.3.2).
    fn reply_subscribe(&self, request: PropertyRequest, header: &[u8], out: &mut Vec<u8>) {
        encode_fixed(
            self.header(request.address, request.source),
            &Message::PropertySubscribeReply(Property {
                request_id: request.request_id,
                header,
                chunks: 1,
                chunk: 1,
                data: &[],
            }),
            out,
        );
    }

    /// Sends the new value of `resource` (JSON, 7-bit ASCII) to every device subscribed to
    /// it (a `"full"` update). Call it when the plugin changes the resource itself; a
    /// change a device made with a set needs no update. Returns how many it went to (data
    /// too large for 16383 chunks goes to none).
    pub fn notify(&mut self, resource: &str, data: &[u8], out: &mut Vec<u8>) -> usize {
        let mut sent = 0;
        for index in 0..self.properties.subscriptions.len() {
            let subscription = self.properties.subscriptions[index];
            if subscription.resource != resource {
                continue;
            }
            self.properties.last_request = (self.properties.last_request + 1) & 0x7f;
            let mut buffer = [0_u8; 48];
            if send_chunked(
                self.header(subscription.address, subscription.subscriber),
                self.properties.last_request,
                Message::PropertySubscribe,
                subscribe_header(SubscribeHeader::Full, subscription.id, &mut buffer),
                data,
                self.max_sysex_of(subscription.subscriber),
                out,
            ) {
                sent += 1;
            }
        }
        sent
    }

    /// Devices subscribed to `resource`.
    pub fn subscribers(&self, resource: &str) -> usize {
        self.properties
            .subscriptions
            .iter()
            .filter(|subscription| subscription.resource == resource)
            .count()
    }
}

/// `{"status":<code>}` in `buffer`, without allocating.
fn status_header(status: PropertyStatus, buffer: &mut [u8; 16]) -> &[u8] {
    let status = status.code();
    let prefix = b"{\"status\":";
    buffer[..prefix.len()].copy_from_slice(prefix);
    let at = write_decimal(buffer, prefix.len(), status);
    buffer[at] = b'}';
    &buffer[..at + 1]
}

/// Writes `value` in decimal at `buffer[at..]`; returns the index after its last digit.
fn write_decimal(buffer: &mut [u8], at: usize, value: u16) -> usize {
    let digits = value.checked_ilog10().map_or(1, |log| log as usize + 1);
    let mut rest = value;
    for slot in buffer[at..at + digits].iter_mut().rev() {
        *slot = b'0' + (rest % 10) as u8;
        rest /= 10;
    }
    at + digits
}

/// The headers that carry a subscription's ID.
#[derive(Clone, Copy)]
enum SubscribeHeader {
    /// The reply to a subscription that was accepted.
    Accepted,
    /// A notification that sends the whole resource.
    Full,
}

/// `{"status":200,"subscribeId":"sub<id>"}` or `{"command":"full","subscribeId":"sub<id>"}`
/// in `buffer`, without allocating.
fn subscribe_header(header: SubscribeHeader, id: u16, buffer: &mut [u8; 48]) -> &[u8] {
    let prefix: &[u8] = match header {
        SubscribeHeader::Accepted => b"{\"status\":200,\"subscribeId\":\"sub",
        SubscribeHeader::Full => b"{\"command\":\"full\",\"subscribeId\":\"sub",
    };
    buffer[..prefix.len()].copy_from_slice(prefix);
    let at = write_decimal(buffer, prefix.len(), id);
    buffer[at..at + 2].copy_from_slice(b"\"}");
    &buffer[..at + 2]
}

/// The `ResourceList` resource: `DeviceInfo` and the plugin's own resources.
fn resource_list_json(resources: &[&str], out: &mut Vec<u8>) {
    out.push(b'[');
    for (index, name) in [DEVICE_INFO]
        .into_iter()
        .chain(resources.iter().copied())
        .enumerate()
    {
        if index > 0 {
            out.push(b',');
        }
        out.extend_from_slice(b"{\"resource\":\"");
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(b"\"}");
    }
    out.push(b']');
}

/// The names of a device that was given none: the four fields are required, so they are
/// there and empty.
const NO_DEVICE_NAMES: &[u8] = br#","manufacturer":"","family":"","model":"","version":"""#;

/// The MIDI-CI `DeviceInfo` resource (Property Exchange Foundational Resources 1.1,
/// section 3.2): the IDs from discovery as JSON arrays, then `names`, the name fields
/// ready to follow them.
fn device_info_json(device: DeviceInfo, names: &[u8], out: &mut Vec<u8>) {
    let list = |out: &mut Vec<u8>, name: &str, bytes: &[u8]| {
        out.push(b'"');
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(b"\":[");
        for (index, byte) in bytes.iter().enumerate() {
            if index > 0 {
                out.push(b',');
            }
            let byte = *byte & 0x7f;
            if byte >= 100 {
                out.push(b'0' + byte / 100);
            }
            if byte >= 10 {
                out.push(b'0' + byte / 10 % 10);
            }
            out.push(b'0' + byte % 10);
        }
        out.push(b']');
    };
    out.push(b'{');
    list(out, "manufacturerId", &device.manufacturer);
    out.push(b',');
    let family = [
        (device.family & 0x7f) as u8,
        ((device.family >> 7) & 0x7f) as u8,
    ];
    list(out, "familyId", &family);
    out.push(b',');
    let model = [
        (device.model & 0x7f) as u8,
        ((device.model >> 7) & 0x7f) as u8,
    ];
    list(out, "modelId", &model);
    out.push(b',');
    list(out, "versionId", &device.revision);
    out.extend_from_slice(if names.is_empty() {
        NO_DEVICE_NAMES
    } else {
        names
    });
    out.push(b'}');
}
