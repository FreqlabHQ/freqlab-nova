//! Shared memory that only its file descriptor names.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

/// A shared memory region, mapped read-write, with no name (only its file descriptor
/// gives access, so nothing is left behind if either side crashes) and a size no holder
/// of the descriptor can change on Linux and macOS.
pub struct SharedMemory {
    pointer: *mut u8,
    len: usize,
    fd: OwnedFd,
}

// SAFETY: the struct owns its mapping and descriptor, neither tied to a thread. It gives
// out only a raw pointer, so every access to the memory is its user's own `unsafe`.
unsafe impl Send for SharedMemory {}
// SAFETY: `&SharedMemory` exposes the pointer, the length and the descriptor number, all
// immutable after construction.
unsafe impl Sync for SharedMemory {}

impl std::fmt::Debug for SharedMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedMemory")
            .field("pointer", &self.pointer)
            .field("len", &self.len)
            .field("fd", &self.fd)
            .finish()
    }
}

impl SharedMemory {
    /// A new zeroed region of `len` bytes.
    ///
    /// # Errors
    ///
    /// `InvalidInput` when `len` is 0 or too large for the OS's file offsets, and the OS
    /// error when the region can't be created, sized, sealed (Linux) or mapped.
    pub fn create(len: usize) -> io::Result<Self> {
        if len == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty region"));
        }
        let size = libc::off_t::try_from(len)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "region too large"))?;
        Self::map(anonymous_region(size)?, len)
    }

    /// Maps a region another process created and sent; `len` is the size its layout
    /// needs, which may be less than the region's.
    ///
    /// # Errors
    ///
    /// `InvalidData` when the region is smaller than `len`, and the OS error when `fd`
    /// can't be inspected or mapped.
    pub fn from_fd(fd: OwnedFd, len: usize) -> io::Result<Self> {
        // SAFETY: `stat` is plain integers, for which all-zero bytes are a valid value.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `fd` is open for the call and `stat` is a live, writable struct.
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if (stat.st_size as u64) < len as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the shared region is smaller than its layout",
            ));
        }
        Self::map(fd, len)
    }

    fn map(fd: OwnedFd, len: usize) -> io::Result<Self> {
        // SAFETY: a null hint lets the kernel choose the address, so no existing mapping is
        // replaced; `fd` is open and holds at least `len` bytes (`create` truncated it to
        // `len`, `from_fd` checked its size).
        let pointer = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if pointer == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            pointer: pointer as *mut u8,
            len,
            fd,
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

    /// The descriptor, to send to the other process.
    pub fn fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

/// A new descriptor for `size` bytes of zeroed shared memory, sealed so no holder can
/// resize it: the process it is sent to holds it read-write, and a region that shrank
/// under a mapping would fault the other side's next access.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn anonymous_region(size: libc::off_t) -> io::Result<OwnedFd> {
    // SAFETY: a static NUL-terminated name, used only for display in /proc.
    let fd = unsafe {
        libc::memfd_create(
            c"nova-shared".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `memfd_create` returned a new descriptor (checked non-negative) that nothing
    // else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: `fd` is the open descriptor owned above.
    if unsafe { libc::ftruncate(fd.as_raw_fd(), size) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
    // SAFETY: `fd` is open and was created with sealing allowed.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, seals) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

/// A new descriptor for `size` bytes of zeroed shared memory, unlinked from its name as
/// soon as it exists. macOS sets a shared memory object's size once, so the process it is
/// sent to can't resize it; on another Unix without that rule, the receiver could.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn anonymous_region(size: libc::off_t) -> io::Result<OwnedFd> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.subsec_nanos());
    // macOS limits shared memory names to 31 bytes.
    let name = format!(
        "/nv{:x}.{:x}.{:x}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
        nanos & 0xff_ffff
    );
    let c_name = std::ffi::CString::new(name).map_err(io::Error::other)?;
    // SAFETY: `c_name` is NUL-terminated and outlives the call.
    let fd = unsafe {
        libc::shm_open(
            c_name.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `shm_open` returned a new descriptor (checked non-negative) that nothing
    // else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: `c_name` is still the live NUL-terminated name created above.
    unsafe { libc::shm_unlink(c_name.as_ptr()) };
    // SAFETY: `fd` is the open descriptor owned above.
    if unsafe { libc::ftruncate(fd.as_raw_fd(), size) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

impl Drop for SharedMemory {
    fn drop(&mut self) {
        // SAFETY: `pointer` and `len` are exactly what `mmap` returned and was given, and
        // the owner is being dropped, so no borrow of the mapping is left.
        unsafe { libc::munmap(self.pointer as *mut libc::c_void, self.len) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_region_is_shared_through_its_descriptor_and_cannot_be_resized() {
        let region = SharedMemory::create(8192).unwrap();
        // SAFETY: a duplicate of a descriptor this test owns.
        let duplicate = unsafe { OwnedFd::from_raw_fd(libc::dup(region.fd())) };
        let other = SharedMemory::from_fd(duplicate, 8192).unwrap();
        // SAFETY: both mappings are 8192 bytes and nothing else touches them.
        unsafe {
            assert_eq!(other.as_ptr().add(8191).read(), 0, "zeroed");
            region.as_ptr().add(8191).write(7);
            assert_eq!(other.as_ptr().add(8191).read(), 7);
        }
        // What a broken peer holding the descriptor could try: shrinking the region under
        // the other side's mapping.
        for size in [4096, 0, 16_384] {
            // SAFETY: a system call on an open descriptor.
            let resized = unsafe { libc::ftruncate(other.fd(), size) };
            assert_ne!(resized, 0, "resized to {size}");
        }
        // SAFETY: still mapped and still 8192 bytes.
        assert_eq!(unsafe { region.as_ptr().add(8191).read() }, 7);
    }

    #[test]
    fn a_descriptor_too_small_for_its_layout_is_refused() {
        let region = SharedMemory::create(4096).unwrap();
        // SAFETY: a duplicate of a descriptor this test owns.
        let duplicate = unsafe { OwnedFd::from_raw_fd(libc::dup(region.fd())) };
        let error = SharedMemory::from_fd(duplicate, 1 << 20).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            SharedMemory::create(0).err().unwrap().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
