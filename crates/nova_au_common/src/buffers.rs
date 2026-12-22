//! `AudioBufferList`s on both sides of a render: the unit's own, made once with room for a
//! bus's channels and pointed at the samples of each render without allocating, and the
//! host's, checked once before anything is written through it.

use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::ptr;

use crate::sys::{AudioBuffer, AudioBufferList};

// The list's storage is laid out by hand as 8-byte words: the count (padded to the
// buffers' alignment), then one two-word `AudioBuffer` per channel.
const _: () = {
    assert!(offset_of!(AudioBufferList, mBuffers) == 8);
    assert!(size_of::<AudioBuffer>() == 16);
    assert!(align_of::<AudioBufferList>() <= align_of::<u64>());
};

/// A unit's own buffer list for one bus.
#[derive(Default)]
pub struct BufferList {
    storage: Vec<u64>,
    channels: u32,
}

impl std::fmt::Debug for BufferList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BufferList")
            .field("channels", &self.channels)
            .field("allocated", &!self.storage.is_empty())
            .finish()
    }
}

impl BufferList {
    /// A list of `channels` mono buffers, all null until [`point`](Self::point). Allocates;
    /// call it off the render thread.
    pub fn new(channels: u32) -> Self {
        let mut storage = vec![0u64; 1 + 2 * channels.max(1) as usize];
        // The first word starts with `mNumberBuffers`.
        storage[0] = u64::from_ne_bytes({
            let mut word = [0u8; 8];
            word[..4].copy_from_slice(&channels.to_ne_bytes());
            word
        });
        Self { storage, channels }
    }

    /// The number of buffers (one per channel) the list was made with.
    pub fn channels(&self) -> u32 {
        self.channels
    }

    /// The list, as a host's pull callback or an upstream unit takes it. A list made by
    /// `Default` has no storage: only lists from [`new`](Self::new) are handed out.
    pub fn as_mut_ptr(&mut self) -> *mut AudioBufferList {
        self.storage.as_mut_ptr().cast()
    }

    /// The list's buffers, one per channel.
    pub fn buffers(&mut self) -> &mut [AudioBuffer] {
        if self.storage.is_empty() {
            return &mut [];
        }
        // SAFETY: `new` sized the storage for the count word and `channels` buffers of
        // two words each (asserted above), aligned as `u64`, and `AudioBuffer` is plain
        // data valid for any bytes, so the words after the first are `channels` buffers.
        unsafe {
            std::slice::from_raw_parts_mut(
                self.storage.as_mut_ptr().add(1).cast::<AudioBuffer>(),
                self.channels as usize,
            )
        }
    }

    /// Points every buffer at `data` (or null) with `bytes` each, and restores the count
    /// (a callee may have changed it).
    pub fn point(&mut self, data: impl Fn(u32) -> *mut c_void, bytes: u32) {
        if let Some(first) = self.storage.first_mut() {
            let mut word = first.to_ne_bytes();
            word[..4].copy_from_slice(&self.channels.to_ne_bytes());
            *first = u64::from_ne_bytes(word);
        }
        for (channel, buffer) in self.buffers().iter_mut().enumerate() {
            *buffer = AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: bytes,
                mData: data(channel as u32),
            };
        }
    }

    /// Where `channel`'s samples are, null when the channel has none or doesn't exist.
    pub fn data(&mut self, channel: u32) -> *mut c_void {
        self.buffers()
            .get(channel as usize)
            .map_or(ptr::null_mut(), |buffer| buffer.mData)
    }
}

/// Which of a host list's buffers came with memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Supplied {
    /// Every buffer: the unit may render straight into them.
    All,
    /// Some or none: the unit points the empty ones at its own samples.
    NotAll,
}

/// The buffers of a list a host passes to a render.
///
/// # Safety
///
/// `list` must point at a live `AudioBufferList` whose `mNumberBuffers` buffers follow its
/// header, exclusively the caller's for `'a`.
pub unsafe fn host_buffers<'a>(list: *mut AudioBufferList) -> &'a mut [AudioBuffer] {
    // SAFETY: guaranteed by the caller.
    unsafe {
        std::slice::from_raw_parts_mut(
            ptr::addr_of_mut!((*list).mBuffers).cast::<AudioBuffer>(),
            (*list).mNumberBuffers as usize,
        )
    }
}

/// Checks a host's buffers for a render of `bytes` per channel: every buffer that has
/// memory must hold `bytes`, and is told that is its size. `None` when one is too small.
pub fn check_host_buffers(buffers: &mut [AudioBuffer], bytes: u32) -> Option<Supplied> {
    let mut supplied = Supplied::All;
    let mut oversized = false;
    for buffer in buffers.iter() {
        if buffer.mData.is_null() {
            supplied = Supplied::NotAll;
        } else if buffer.mDataByteSize < bytes {
            return None;
        } else {
            oversized |= buffer.mDataByteSize != bytes;
        }
    }
    // Nothing is written before every buffer has passed; hosts usually state the exact
    // size, and then nothing needs writing.
    if oversized {
        for buffer in buffers.iter_mut().filter(|buffer| !buffer.mData.is_null()) {
            buffer.mDataByteSize = bytes;
        }
    }
    Some(supplied)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer(data: *mut c_void, bytes: u32) -> AudioBuffer {
        AudioBuffer {
            mNumberChannels: 1,
            mDataByteSize: bytes,
            mData: data,
        }
    }

    #[test]
    fn a_list_points_each_channel_at_its_samples() {
        let mut samples = [[0.0f32; 4]; 3];
        let base = samples.as_mut_ptr();
        let mut list = BufferList::new(3);
        list.point(|channel| base.wrapping_add(channel as usize).cast(), 16);
        // SAFETY: the list's own header.
        assert_eq!(unsafe { (*list.as_mut_ptr()).mNumberBuffers }, 3);
        assert_eq!(list.data(2), samples[2].as_mut_ptr().cast());
        assert_eq!(list.buffers()[1].mDataByteSize, 16);
    }

    #[test]
    fn a_channel_the_list_does_not_have_has_no_data() {
        let mut empty = BufferList::new(0);
        assert!(empty.buffers().is_empty());
        assert!(empty.data(0).is_null());
        let mut unmade = BufferList::default();
        assert!(unmade.data(0).is_null());
        let mut stereo = BufferList::new(2);
        assert!(stereo.data(2).is_null());
    }

    #[test]
    fn the_list_is_read_through_the_system_layout() {
        let mut list = BufferList::new(2);
        let mut samples = [0.0f32; 8];
        let base = samples.as_mut_ptr();
        list.point(|channel| base.wrapping_add(4 * channel as usize).cast(), 16);
        // SAFETY: a list of two buffers, read as a host reads it.
        let seen = unsafe { host_buffers(list.as_mut_ptr()) };
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].mData, base.wrapping_add(4).cast());
    }

    #[test]
    fn a_host_buffer_smaller_than_the_render_is_refused() {
        let mut samples = [0.0f32; 4];
        let data = samples.as_mut_ptr().cast();
        let mut short = [buffer(data, 32), buffer(data, 8)];
        assert_eq!(check_host_buffers(&mut short, 16), None);
        assert_eq!(
            short[0].mDataByteSize, 32,
            "nothing is written before a refusal"
        );
    }

    #[test]
    fn buffers_with_memory_are_sized_and_empty_ones_reported() {
        let mut samples = [0.0f32; 8];
        let data = samples.as_mut_ptr().cast();
        let mut all = [buffer(data, 32), buffer(data, 16)];
        assert_eq!(check_host_buffers(&mut all, 16), Some(Supplied::All));
        assert_eq!(all[0].mDataByteSize, 16);
        let mut mixed = [buffer(data, 32), buffer(ptr::null_mut(), 0)];
        assert_eq!(check_host_buffers(&mut mixed, 16), Some(Supplied::NotAll));
        assert_eq!(mixed[1].mDataByteSize, 0, "the unit sizes what it points");
        assert_eq!(check_host_buffers(&mut [], 16), Some(Supplied::All));
    }
}
