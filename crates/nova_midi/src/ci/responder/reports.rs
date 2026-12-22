//! The responder's process inquiry reports, profile details and profile list changes.

use super::super::{Address, Message, Muid, Profile, encode, encode_fixed, status};
use super::{OfferedProfile, ProfileDetailsRequest, ReportOut, ReportRequest, Responder};
use crate::state::MidiState;

impl Responder {
    /// Sends a MIDI message report: the reply naming what follows, the messages from
    /// `state` (in the protocol given to [`with_process_inquiry`]), then the end. See
    /// [`ReportOut`] for the order they must go out in. Doesn't allocate, given room in its
    /// scratch buffer (reserved by [`with_process_inquiry`]).
    ///
    /// [`with_process_inquiry`]: Self::with_process_inquiry
    pub fn midi_report(
        &mut self,
        request: ReportRequest,
        state: &MidiState,
        mut emit: impl FnMut(ReportOut<'_>),
    ) {
        let header = self.header(request.address, request.source);
        self.scratch.clear();
        encode_fixed(
            header,
            &Message::MidiReportReply(request.selection),
            &mut self.scratch,
        );
        emit(ReportOut::SysEx(&self.scratch));
        let channel = match request.address {
            Address::Channel(channel) => Some(channel),
            _ => None,
        };
        state.report(request.selection, request.protocol, channel, |message| {
            emit(ReportOut::Midi(message))
        });
        self.scratch.clear();
        encode_fixed(header, &Message::MidiReportEnd, &mut self.scratch);
        emit(ReportOut::SysEx(&self.scratch));
    }

    /// Answers a profile details inquiry with `data` (its format is the profile's, or the
    /// common rules' for targets below 0x40). Data longer than 16383 bytes gets a NAK.
    pub fn reply_profile_details(
        &self,
        request: ProfileDetailsRequest,
        data: &[u8],
        out: &mut Vec<u8>,
    ) {
        let ProfileDetailsRequest {
            source,
            address,
            profile,
            target,
        } = request;
        let sent = encode(
            self.header(address, source),
            &Message::ProfileDetailsReply {
                profile,
                target,
                data,
            },
            out,
        );
        if sent.is_err() {
            let inquiry = Message::ProfileDetails { profile, target };
            self.nak(address, source, &inquiry, status::NAK, profile, out);
        }
    }

    /// Offers another profile, off, and tells every device (Profile Added Report on
    /// `address`). Allocates if the profile list is full.
    pub fn add_profile(&mut self, profile: Profile, address: Address, out: &mut Vec<u8>) {
        if self.offered(profile).is_some() {
            return;
        }
        self.profiles.push(OfferedProfile {
            profile,
            enabled: false,
        });
        encode_fixed(
            self.header(address, Muid::BROADCAST),
            &Message::ProfileAdded { profile },
            out,
        );
    }

    /// Stops offering a profile: a Profile Disabled Report first if it was on, then a
    /// Profile Removed Report, both to every device.
    pub fn remove_profile(&mut self, profile: Profile, address: Address, out: &mut Vec<u8>) {
        let Some(index) = self
            .profiles
            .iter()
            .position(|offered| offered.profile == profile)
        else {
            return;
        };
        let removed = self.profiles.remove(index);
        let broadcast = self.header(address, Muid::BROADCAST);
        if removed.enabled {
            let disabled = Message::ProfileDisabled {
                profile,
                channels: 0,
            };
            encode_fixed(broadcast, &disabled, out);
        }
        encode_fixed(broadcast, &Message::ProfileRemoved { profile }, out);
    }
}
