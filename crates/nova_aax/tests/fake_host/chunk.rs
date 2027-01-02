//! A plug-in chunk as the host allocates it.

use nova_aax::sys::*;

/// A chunk as the host allocates it: the header, then the data, then a canary no
/// plug-in may touch.
pub(crate) struct Chunk {
    words: Vec<u64>,
    /// Where the canary starts, in bytes.
    end: usize,
}

const CHUNK_CANARY: u8 = 0xC5;
const CHUNK_CANARY_BYTES: usize = 64;

impl Chunk {
    pub(super) fn new(id: AAX_CTypeID, size: usize) -> Self {
        let end = Self::data_offset() + size;
        let mut chunk = Self {
            words: vec![0; (end + CHUNK_CANARY_BYTES).div_ceil(8)],
            end,
        };
        chunk.bytes_mut()[end..].fill(CHUNK_CANARY);
        let header = chunk.header_mut();
        header.fChunkID = id;
        header.fSize = size as i32;
        chunk
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the words are initialised, and any byte pattern is a `u8`.
        unsafe { std::slice::from_raw_parts(self.words.as_ptr().cast(), self.words.len() * 8) }
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as `bytes`, through the exclusive borrow.
        unsafe {
            std::slice::from_raw_parts_mut(self.words.as_mut_ptr().cast(), self.words.len() * 8)
        }
    }

    pub(super) fn canary_is_intact(&self) -> bool {
        self.bytes()[self.end..]
            .iter()
            .all(|&byte| byte == CHUNK_CANARY)
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut AAX_SPlugInChunk {
        self.words.as_mut_ptr().cast()
    }

    pub(super) fn header(&self) -> &AAX_SPlugInChunk {
        // SAFETY: the buffer is at least a header long, aligned for it (the struct's
        // alignment is at most a word's), and zero is valid for every field.
        unsafe { &*self.words.as_ptr().cast() }
    }

    fn header_mut(&mut self) -> &mut AAX_SPlugInChunk {
        // SAFETY: as `header`, through the exclusive borrow.
        unsafe { &mut *self.words.as_mut_ptr().cast() }
    }

    fn data_offset() -> usize {
        std::mem::offset_of!(AAX_SPlugInChunk, fData)
    }

    pub(super) fn data(&self) -> &[u8] {
        let start = Self::data_offset();
        &self.bytes()[start..start + self.header().fSize as usize]
    }

    /// A chunk holding `data`, as the host passes one to the plug-in.
    pub(crate) fn holding(id: AAX_CTypeID, data: &[u8]) -> Self {
        let mut chunk = Self::new(id, data.len());
        let start = Self::data_offset();
        chunk.bytes_mut()[start..start + data.len()].copy_from_slice(data);
        chunk
    }
}
