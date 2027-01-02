//! Polling the helper without waiting on it: each poll reads the answer to the one before
//! (if it has come) and asks again, so the host's main thread never waits while the
//! helper's is busy (a plugin's editor drawing, say). What the plugin asks of the host,
//! and the parameter values kept on the host's side that may have changed, arrive a poll
//! later.
//!
//! Answers come in the order of the requests, so a call that waits for its own answer
//! first reads the poll's; one still owed after a call's time limit is a hung helper.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::Inner;
use super::protocol::{Reply, Request, recv_if_started_within, send, timed_out};
use crate::HostRequest;

/// The shortest look there is: a channel given no time doesn't look at all.
const LOOK: Duration = Duration::from_micros(1);

/// What became of the poll's answer.
pub(super) enum Owed {
    /// None is owed, or it has been read.
    Settled,
    /// Still on its way.
    Pending,
}

impl Inner {
    pub(super) fn poll(&mut self) -> Vec<HostRequest> {
        self.watch();
        if self
            .link
            .as_ref()
            .is_some_and(|link| link.automated.swap(false, Ordering::AcqRel))
        {
            self.state_stale = true;
            self.cache.values_stale();
        }
        // One question at a time: the last poll's answer, or a snapshot's, is read before
        // the next is asked.
        if !self.snapshot_pending()
            && self.process.is_some()
            && matches!(self.settle_poll(LOOK), Owed::Settled)
        {
            // Keep what a restart restores close to what the plugin holds, without asking
            // for its whole state on every poll.
            let snapshot = self.state_stale
                && self
                    .state_read
                    .is_none_or(|read| read.elapsed() >= Duration::from_secs(1));
            if snapshot {
                self.ask_for_snapshot();
            } else {
                self.ask_to_poll();
            }
        }
        std::mem::take(&mut self.reports)
    }

    /// Asks the helper what the plugin asks of the host; the answer is read later.
    fn ask_to_poll(&mut self) {
        let Some(process) = &mut self.process else {
            return;
        };
        // The values that may have changed where the host can't see (automation, the
        // plugin's own rounding) are asked again with it.
        let refresh = self.cache.take_stale_values();
        match send(&mut process.channel, &Request::Poll(refresh), &[], &[]) {
            Ok(()) => self.poll_owed = Some(Instant::now()),
            // A helper that stopped reading is hung, not gone.
            Err(error) => {
                self.lost(timed_out(&error));
            }
        }
    }

    /// Reads the owed poll's answer, waiting up to `wait` for it to start. One owed for
    /// longer than a call's time limit is a hung helper, which is stopped.
    pub(super) fn settle_poll(&mut self, wait: Duration) -> Owed {
        let Some(asked) = self.poll_owed else {
            return Owed::Settled;
        };
        let Some(process) = &mut self.process else {
            self.poll_owed = None;
            return Owed::Settled;
        };
        let rest = self.options.call_timeout;
        match recv_if_started_within::<Reply>(&mut process.channel, wait, rest) {
            Ok((reply, _)) => {
                self.poll_owed = None;
                match reply {
                    Reply::Polled { requests, values } => {
                        self.cache.refreshed(&values);
                        self.heard(requests);
                    }
                    other => log::warn!(
                        target: "nova_plugin_host::remote",
                        "{}: a poll answered {other:?}",
                        self.name
                    ),
                }
                Owed::Settled
            }
            Err(error) if timed_out(&error) && !self.exited() => {
                if asked.elapsed() >= self.options.call_timeout {
                    self.poll_owed = None;
                    self.lost(true);
                    Owed::Settled
                } else {
                    Owed::Pending
                }
            }
            Err(_) => {
                self.poll_owed = None;
                self.lost(false);
                Owed::Settled
            }
        }
    }

    /// What the plugin asked of the host, for the next poll to hand over.
    fn heard(&mut self, requests: Vec<HostRequest>) {
        self.cache.heard(&requests);
        if requests.iter().any(|request| {
            matches!(
                request,
                HostRequest::StateDirty | HostRequest::ParamChanged { .. }
            )
        }) {
            self.state_stale = true;
        }
        self.reports.extend(requests);
    }
}
