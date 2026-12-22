//! The plug-in's state as the host stores it: one chunk, sized and then copied, set and
//! compared.

use super::*;

pub(super) unsafe extern "system" fn get_number_of_chunks(
    this: *mut c_void,
    out: *mut i32,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_instance("aax GetNumberOfChunks", this, |instance| {
            write_out(out, i32::from(instance.caps.state.is_some()))
        })
    }
}

pub(super) unsafe extern "system" fn get_chunk_id_from_index(
    this: *mut c_void,
    index: i32,
    out: *mut AAX_CTypeID,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_instance("aax GetChunkIDFromIndex", this, |instance| {
            if index == 0 && instance.caps.state.is_some() {
                write_out(out, STATE_CHUNK_ID)
            } else {
                AAX_ERROR_INVALID_CHUNK_INDEX
            }
        })
    }
}

pub(super) unsafe extern "system" fn get_chunk_size(
    this: *mut c_void,
    chunk: AAX_CTypeID,
    out: *mut u32,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs).
    unsafe {
        with_instance("aax GetChunkSize", this, |instance| {
            if chunk != STATE_CHUNK_ID {
                return AAX_ERROR_INVALID_CHUNK_ID;
            }
            // The state is saved here and copied by the `GetChunk` that follows, so both
            // see the same bytes. Chunk sizes are `i32` in the chunk itself.
            match instance.prepare_chunk().map(i32::try_from) {
                Some(Ok(size)) => write_out(out, size as u32),
                Some(Err(_)) => {
                    log::warn!("aax: the state is too large for a chunk");
                    AAX_ERROR_INCORRECT_CHUNK_SIZE
                }
                None => AAX_ERROR_INCORRECT_CHUNK_SIZE,
            }
        })
    }
}

pub(super) unsafe extern "system" fn get_chunk(
    this: *mut c_void,
    chunk: AAX_CTypeID,
    out: *mut AAX_SPlugInChunk,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs): `out` is null or a chunk the host
    // allocated with room for the data size `GetChunkSize` last answered.
    unsafe {
        with_instance("aax GetChunk", this, |instance| {
            if chunk != STATE_CHUNK_ID {
                return AAX_ERROR_INVALID_CHUNK_ID;
            }
            if out.is_null() {
                return AAX_ERROR_NULL_ARGUMENT;
            }
            // Only ever the bytes whose size the host was told: a state saved now could
            // be longer than the chunk it allocated.
            let Some(bytes) = instance.reported_chunk() else {
                log::warn!("aax: GetChunk without a GetChunkSize before it");
                return AAX_ERROR_INCORRECT_CHUNK_SIZE;
            };
            let mut name = [0; 32];
            name[..STATE_CHUNK_NAME.len()].copy_from_slice(STATE_CHUNK_NAME);
            // Every write goes through `out` itself: the data runs past the struct's
            // one-byte array, where a reference to the header could not reach.
            (&raw mut (*out).fVersion).write(STATE_CHUNK_VERSION);
            (&raw mut (*out).fSize).write(bytes.len() as i32);
            (&raw mut (*out).fName).write(name);
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                (&raw mut (*out).fData).cast::<u8>(),
                bytes.len(),
            );
            AAX_SUCCESS
        })
    }
}

/// The bytes of a chunk the host passes.
///
/// # Safety
///
/// `chunk` is null or a chunk whose data runs `fSize` bytes past its header.
unsafe fn chunk_bytes<'a>(chunk: *const AAX_SPlugInChunk) -> Result<&'a [u8], AAX_Result> {
    if chunk.is_null() {
        return Err(AAX_ERROR_NULL_ARGUMENT);
    }
    // SAFETY: a live chunk (the caller's guarantee).
    let size =
        usize::try_from(unsafe { (*chunk).fSize }).map_err(|_| AAX_ERROR_INCORRECT_CHUNK_SIZE)?;
    // Addressed from `chunk` itself: the data runs past the struct's one-byte array.
    // SAFETY: the chunk's data is `fSize` bytes from `fData` on (the caller's guarantee).
    Ok(unsafe { std::slice::from_raw_parts((&raw const (*chunk).fData).cast::<u8>(), size) })
}

pub(super) unsafe extern "system" fn set_chunk(
    this: *mut c_void,
    chunk_id: AAX_CTypeID,
    chunk: *const AAX_SPlugInChunk,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs): the chunk's data is `fSize` bytes long.
    unsafe {
        with_instance("aax SetChunk", this, |instance| {
            if chunk_id != STATE_CHUNK_ID {
                return AAX_ERROR_INVALID_CHUNK_ID;
            }
            let bytes = match chunk_bytes(chunk) {
                Ok(bytes) => bytes,
                Err(result) => return result,
            };
            if bytes.len() > nova_format_runtime::MAX_STATE_BYTES {
                log::warn!("aax: refusing a chunk of {} bytes", bytes.len());
                return AAX_ERROR_MALFORMED_CHUNK;
            }
            if instance.restore_state(bytes) {
                AAX_SUCCESS
            } else {
                AAX_ERROR_MALFORMED_CHUNK
            }
        })
    }
}

pub(super) unsafe extern "system" fn compare_active_chunk(
    this: *mut c_void,
    chunk: *const AAX_SPlugInChunk,
    out: *mut AAX_CBoolean,
) -> AAX_Result {
    // SAFETY: the vtable contract (module docs): the chunk's data is `fSize` bytes long.
    unsafe {
        with_instance("aax CompareActiveChunk", this, |instance| {
            let bytes = match chunk_bytes(chunk) {
                Ok(bytes) => bytes,
                Err(result) => return result,
            };
            // `chunk_bytes` found the chunk not null.
            if (*chunk).fChunkID != STATE_CHUNK_ID {
                return write_out(out, 0);
            }
            write_out(out, AAX_CBoolean::from(instance.state_equals(bytes)))
        })
    }
}
