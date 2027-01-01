//! Shared memory that only its handle names (Windows): an unnamed section backed by the
//! paging file. A section's size is fixed when it is made, so the helper, which holds a
//! handle to it, can't shrink it under the host's mapping.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};

use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    PAGE_READWRITE, UnmapViewOfFile,
};

/// A shared memory region, mapped read-write, with no name: only its handle gives access,
/// so nothing is left behind if either side crashes.
pub struct SharedMemory {
    pointer: *mut u8,
    len: usize,
    handle: OwnedHandle,
}

// SAFETY: the struct owns its mapping and handle, neither tied to a thread. It gives out
// only a raw pointer, so every access to the memory is its user's own `unsafe`.
unsafe impl Send for SharedMemory {}
// SAFETY: `&SharedMemory` exposes the pointer, the length and the handle, all immutable
// after construction.
unsafe impl Sync for SharedMemory {}

impl std::fmt::Debug for SharedMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedMemory")
            .field("pointer", &self.pointer)
            .field("len", &self.len)
            .field("handle", &self.handle)
            .finish()
    }
}

impl SharedMemory {
    /// A new zeroed region of `len` bytes.
    ///
    /// # Errors
    ///
    /// `InvalidInput` when `len` is 0, and the OS error when the section can't be made or
    /// mapped.
    pub fn create(len: usize) -> io::Result<Self> {
        if len == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty region"));
        }
        let size = len as u64;
        // SAFETY: a section of the paging file (no file handle), unnamed, with no
        // attributes; a new section's pages are zero.
        let section = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                (size >> 32) as u32,
                size as u32,
                std::ptr::null(),
            )
        };
        if section.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle was just created and is owned here.
        Self::map(unsafe { OwnedHandle::from_raw_handle(section) }, len)
    }

    /// Maps a region another process created and sent (its handle, duplicated into this
    /// process); `len` is the size its layout needs, which may be less than the region's.
    ///
    /// # Errors
    ///
    /// The OS error when the section can't be mapped, as when it is smaller than `len`.
    pub fn from_handle(handle: OwnedHandle, len: usize) -> io::Result<Self> {
        if len == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty region"));
        }
        Self::map(handle, len)
    }

    fn map(handle: OwnedHandle, len: usize) -> io::Result<Self> {
        // SAFETY: a live section handle; a view of `len` bytes from the start, which fails
        // when the section is smaller.
        let view = unsafe { MapViewOfFile(handle.as_raw_handle(), FILE_MAP_ALL_ACCESS, 0, 0, len) };
        if view.Value.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            pointer: view.Value.cast(),
            len,
            handle,
        })
    }

    /// The start of the mapping, valid for [`len`](Self::len) bytes while `self` lives.
    /// The other process writes the same memory, so every access is the caller's
    /// `unsafe`, synchronised by the protocol that shares it.
    pub fn as_ptr(&self) -> *mut u8 {
        self.pointer
    }

    /// The mapped size in bytes.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Always false: a region is never empty.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The section's handle, to duplicate into the other process.
    pub fn handle(&self) -> RawHandle {
        self.handle.as_raw_handle()
    }
}

impl Drop for SharedMemory {
    fn drop(&mut self) {
        // SAFETY: the view `map` made, unmapped once; the handle closes after.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.pointer.cast(),
            })
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_region_is_zeroed_shared_and_refuses_a_bigger_layout() {
        let region = SharedMemory::create(4096).unwrap();
        // SAFETY: the region's own bytes.
        let bytes = unsafe { std::slice::from_raw_parts_mut(region.as_ptr(), region.len()) };
        assert!(bytes.iter().all(|&byte| byte == 0));
        bytes[7] = 42;
        let handle = region.handle.try_clone().unwrap();
        let other = SharedMemory::from_handle(handle, 4096).unwrap();
        // SAFETY: the other mapping of the same region.
        assert_eq!(unsafe { *other.as_ptr().add(7) }, 42);
        let too_big = SharedMemory::from_handle(region.handle.try_clone().unwrap(), 1 << 20);
        assert!(too_big.is_err());
        assert!(SharedMemory::create(0).is_err());
    }
}
