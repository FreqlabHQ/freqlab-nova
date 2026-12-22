//! Registered and non-registered parameter numbers (RPN/NRPN): a parameter is selected
//! with CC 101/100 (RPN) or CC 99/98 (NRPN) and set with data entry on CC 6 and 38.
//!
//! One set of rules serves every reader in the crate ([`ParameterNumbers`], the
//! [MIDI 1.0 → 2.0 translator](crate::ump::translate::Midi1ToMidi2), the per-channel
//! [`MidiState`](crate::state::MidiState) and a file track's
//! [`controller_state`](crate::file::sequence::controller_state)):
//!
//! - The four selectors are four controllers. Each keeps its value, and data entry goes to
//!   the pair written last, so an RPN selection is still there after an NRPN was used.
//! - Data entry does nothing until both halves of that pair have arrived.
//! - RPN 127/127 is the null function: data entry does nothing while it is selected.
//!   NRPN 127/127 is an ordinary parameter (MIDI defines no null NRPN).
//! - Data increment and decrement (CC 96/97) aren't read.
//! - Reset All Controllers (CC 121) sets all four selectors to 127 (RP-015), which leaves
//!   the null function selected.

/// The selector controllers, MSB then LSB.
const RPN_SELECT: [u8; 2] = [101, 100];
const NRPN_SELECT: [u8; 2] = [99, 98];
/// Data entry MSB and LSB.
const DATA_MSB: u8 = 6;
const DATA_LSB: u8 = 38;
/// RPN 127/127, the null function.
const NULL: u16 = 0x3fff;
/// Reset All Controllers, the channel mode message.
const RESET_ALL_CONTROLLERS: u8 = 121;

/// A parameter data entry lands on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Selected {
    /// RPN, or NRPN.
    pub(crate) registered: bool,
    /// 14-bit: `msb << 7 | lsb`.
    pub(crate) number: u16,
}

/// One channel's parameter selection: the value of each selector controller and which
/// pair was written last.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Selection {
    registered: bool,
    /// MSB and LSB of each pair, once received.
    rpn: [Option<u8>; 2],
    nrpn: [Option<u8>; 2],
}

impl Selection {
    /// Takes a controller. True if it was a selector (CC 98..=101), which this now holds.
    pub(crate) fn select(&mut self, controller: u8, value: u8) -> bool {
        let (registered, pair, selectors) = match controller {
            98 | 99 => (false, &mut self.nrpn, NRPN_SELECT),
            100 | 101 => (true, &mut self.rpn, RPN_SELECT),
            _ => return false,
        };
        pair[usize::from(controller == selectors[1])] = Some(value & 0x7f);
        self.registered = registered;
        true
    }

    /// Reset All Controllers: every selector at 127, data entry on the null function.
    pub(crate) fn reset(&mut self) {
        *self = Self {
            registered: true,
            rpn: [Some(0x7f); 2],
            nrpn: [Some(0x7f); 2],
        };
    }

    /// The parameter data entry sets now: `None` until both halves of the pair written
    /// last have arrived, and while the null function is selected.
    pub(crate) fn selected(&self) -> Option<Selected> {
        let [Some(msb), Some(lsb)] = self.pair() else {
            return None;
        };
        let number = (u16::from(msb) << 7) | u16::from(lsb);
        (!(self.registered && number == NULL)).then_some(Selected {
            registered: self.registered,
            number,
        })
    }

    fn pair(&self) -> [Option<u8>; 2] {
        if self.registered { self.rpn } else { self.nrpn }
    }

    /// The selector messages that were received for the pair written last, MSB first: what
    /// puts a receiver's selection where this one stands.
    pub(crate) fn selectors(&self, channel: u8) -> impl Iterator<Item = [u8; 3]> + use<> {
        let controllers = if self.registered {
            RPN_SELECT
        } else {
            NRPN_SELECT
        };
        let status = 0xb0 | (channel & 15);
        self.pair()
            .into_iter()
            .zip(controllers)
            .filter_map(move |(value, controller)| Some([status, controller, value?]))
    }
}

/// A parameter-number change decoded from controllers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParameterNumberChange {
    /// 0..=15.
    pub channel: u8,
    /// RPN (CC 101/100) or NRPN (CC 99/98).
    pub registered: bool,
    /// The parameter, 14-bit: `msb << 7 | lsb` (RPN 0 is pitch-bend range, 6 MPE
    /// configuration).
    pub number: u16,
    /// Data entry MSB (CC 6).
    pub value_msb: u8,
    /// Data entry LSB (CC 38), once one arrived for this MSB.
    pub value_lsb: Option<u8>,
}

impl ParameterNumberChange {
    /// The 14-bit value (the LSB as 0 until it arrives).
    pub fn value(&self) -> u16 {
        (u16::from(self.value_msb) << 7) | u16::from(self.value_lsb.unwrap_or(0))
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Channel {
    selection: Selection,
    data_msb: Option<u8>,
}

/// Reads RPN and NRPN changes out of a stream of controllers, per channel, by the
/// [module's rules](self). Feed it every controller; it reports a change on data entry:
/// once for the MSB (CC 6), and again when an LSB (CC 38) refines it. A new selection
/// forgets the data entry MSB.
#[derive(Debug, Clone, Default)]
pub struct ParameterNumbers {
    channels: [Channel; 16],
}

impl ParameterNumbers {
    /// Nothing selected on any channel.
    pub fn new() -> Self {
        Self::default()
    }

    /// One controller (7-bit value) on `channel`. Returns the change it completes, if any.
    pub fn feed(
        &mut self,
        channel: u8,
        controller: u8,
        value: u8,
    ) -> Option<ParameterNumberChange> {
        let channel = channel & 15;
        let state = &mut self.channels[usize::from(channel)];
        let value = value & 0x7f;
        let value_lsb = match controller {
            DATA_MSB => {
                state.data_msb = Some(value);
                None
            }
            DATA_LSB => Some(value),
            RESET_ALL_CONTROLLERS => {
                state.selection.reset();
                state.data_msb = None;
                return None;
            }
            _ => {
                if state.selection.select(controller, value) {
                    state.data_msb = None;
                }
                return None;
            }
        };
        let selected = state.selection.selected()?;
        Some(ParameterNumberChange {
            channel,
            registered: selected.registered,
            number: selected.number,
            value_msb: state.data_msb?,
            value_lsb,
        })
    }

    /// Forgets every selection (a reset).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// The four controllers that set a registered (RPN) or non-registered (NRPN) parameter
/// `number` (14-bit) to `value` (14-bit) on `channel`: selection MSB and LSB, then data
/// entry MSB (CC 6) and LSB (CC 38). Each is `[status, controller, value]`.
pub fn parameter_number(channel: u8, registered: bool, number: u16, value: u16) -> [[u8; 3]; 4] {
    let status = 0xb0 | (channel & 15);
    let [select_msb, select_lsb] = if registered { RPN_SELECT } else { NRPN_SELECT };
    [
        [status, select_msb, ((number >> 7) & 0x7f) as u8],
        [status, select_lsb, (number & 0x7f) as u8],
        [status, DATA_MSB, ((value >> 7) & 0x7f) as u8],
        [status, DATA_LSB, (value & 0x7f) as u8],
    ]
}

/// Deselects the parameter, RPN or NRPN (RPN 127/127, the null function), so stray data
/// entry does nothing.
pub fn null_parameter(channel: u8) -> [[u8; 3]; 2] {
    let status = 0xb0 | (channel & 15);
    [
        [status, RPN_SELECT[0], (NULL >> 7) as u8],
        [status, RPN_SELECT[1], (NULL & 0x7f) as u8],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpn_data_entry_msb_then_lsb() {
        let mut numbers = ParameterNumbers::new();
        assert_eq!(numbers.feed(2, 101, 0), None);
        assert_eq!(numbers.feed(2, 100, 0), None);
        let msb = numbers.feed(2, 6, 12).unwrap();
        assert_eq!(
            (msb.registered, msb.number, msb.value_msb, msb.value_lsb),
            (true, 0, 12, None)
        );
        let lsb = numbers.feed(2, 38, 50).unwrap();
        assert_eq!(lsb.value(), (12 << 7) | 50);
        // Another channel has its own selection.
        assert_eq!(numbers.feed(3, 6, 1), None);
    }

    #[test]
    fn nrpn_is_reported_as_such_and_null_rpn_is_silent() {
        let mut numbers = ParameterNumbers::new();
        numbers.feed(0, 101, 0);
        numbers.feed(0, 100, 0);
        numbers.feed(0, 99, 1);
        numbers.feed(0, 98, 2);
        let change = numbers.feed(0, 6, 64).unwrap();
        assert!(!change.registered);
        assert_eq!(change.number, (1 << 7) | 2);
        numbers.feed(0, 101, 127);
        numbers.feed(0, 100, 127);
        assert_eq!(numbers.feed(0, 6, 1), None);
        // An LSB with no MSB since the selection is ignored.
        numbers.feed(0, 101, 0);
        numbers.feed(0, 100, 0);
        assert_eq!(numbers.feed(0, 38, 5), None);
    }

    #[test]
    fn each_pair_of_selectors_keeps_its_value_while_the_other_is_used() {
        let mut numbers = ParameterNumbers::new();
        for (controller, value) in [(101, 0), (100, 5), (99, 1), (98, 2)] {
            numbers.feed(0, controller, value);
        }
        assert_eq!(numbers.feed(0, 6, 9).map(|c| (c.registered, c.number)), {
            Some((false, (1 << 7) | 2))
        });
        // One RPN selector again: the RPN pair is back, its other half as it was left.
        numbers.feed(0, 101, 0);
        assert_eq!(
            numbers.feed(0, 6, 9).map(|c| (c.registered, c.number)),
            Some((true, 5))
        );
        // Half an NRPN pair on a channel that never had the other half selects nothing.
        numbers.feed(1, 101, 0);
        numbers.feed(1, 100, 0);
        numbers.feed(1, 99, 3);
        assert_eq!(numbers.feed(1, 6, 9), None);
    }

    #[test]
    fn only_the_registered_127_127_is_the_null_function() {
        let mut numbers = ParameterNumbers::new();
        numbers.feed(0, 99, 127);
        numbers.feed(0, 98, 127);
        let change = numbers.feed(0, 6, 1).unwrap();
        assert_eq!((change.registered, change.number), (false, 0x3fff));
        for [_, controller, value] in null_parameter(0) {
            numbers.feed(0, controller, value);
        }
        assert_eq!(numbers.feed(0, 6, 1), None);
    }

    #[test]
    fn reset_all_controllers_leaves_the_null_function_selected() {
        let mut numbers = ParameterNumbers::new();
        numbers.feed(0, 101, 0);
        numbers.feed(0, 100, 0);
        assert!(numbers.feed(0, 6, 12).is_some());
        numbers.feed(0, 121, 0);
        assert_eq!(numbers.feed(0, 6, 12), None);
        assert_eq!(numbers.feed(0, 38, 1), None);
        // The NRPN selectors went to 127 too: one half sent afterwards pairs with that.
        numbers.feed(0, 98, 5);
        let change = numbers.feed(0, 6, 1).unwrap();
        assert_eq!((change.registered, change.number), (false, (127 << 7) | 5));
        // Another channel keeps its selection.
        numbers.feed(1, 101, 0);
        numbers.feed(1, 100, 0);
        numbers.feed(0, 121, 0);
        assert!(numbers.feed(1, 6, 12).is_some());
    }

    #[test]
    fn generated_parameter_numbers_read_back() {
        let mut detector = ParameterNumbers::new();
        let mut last = None;
        for [status, controller, value] in parameter_number(3, false, 300, 9_000) {
            last = detector.feed(status & 15, controller, value).or(last);
        }
        let change = last.unwrap();
        assert_eq!(
            (
                change.channel,
                change.registered,
                change.number,
                change.value()
            ),
            (3, false, 300, 9_000)
        );
        assert_eq!(null_parameter(0), [[0xb0, 101, 127], [0xb0, 100, 127]]);
    }
}
