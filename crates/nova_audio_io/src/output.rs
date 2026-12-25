//! The files behind the writers.
//!
//! A one-shot writer goes through [`replace_file`]: its file takes the place of an
//! existing one only when it is whole.
//!
//! A block writer writes its path in place, because a recording has to survive the
//! process that makes it: what a crash leaves must already be at the path, which a file
//! renamed in at the end would not be.
//!
//! A block writer rewrites its header once it knows how much audio follows, so the file
//! must always hold audio the header can describe. [`Output`] buffers whole blocks and
//! remembers how many frames the file held the last time a buffer reached it complete.
//! When a write fails (a full disk), [`Output::roll_back`] throws the buffer away and
//! cuts the file back to that point: the header is then rewritten in place, which needs
//! no new space, and the file reads correctly up to the failure.

use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

use nova_files::AtomicFile;

/// Writes `path` whole: `write` fills a buffered file beside it, which is renamed over
/// `path` once it is complete. When `write` or the rename fails, `path` is as it was.
pub(crate) fn replace_file(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<AtomicFile>) -> io::Result<()>,
) -> io::Result<()> {
    let mut out = BufWriter::new(AtomicFile::create(path)?);
    write(&mut out)?;
    out.into_inner()
        .map_err(io::IntoInnerError::into_error)?
        .commit()
}

/// Where an [`Output`] puts its bytes: a file, or in tests something that fails on cue.
pub(crate) trait Sink: Write + Seek + Send {
    /// Cuts the sink to `len` bytes.
    fn truncate(&mut self, len: u64) -> io::Result<()>;
}

impl Sink for File {
    fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.set_len(len)
    }
}

/// Bytes buffered before they are handed to the sink.
const BUFFER: usize = 64 << 10;

pub(crate) struct Output {
    sink: Box<dyn Sink>,
    /// Whole blocks that haven't reached the sink.
    buffer: Vec<u8>,
    /// The sink's length, and the frames it held, when a buffer last reached it complete.
    len: u64,
    frames: u64,
}

impl Output {
    /// Creates `path`, replacing it.
    pub(crate) fn create(path: &Path) -> io::Result<Self> {
        Ok(Self::new(Box::new(File::create(path)?)))
    }

    pub(crate) fn new(sink: Box<dyn Sink>) -> Self {
        Self {
            sink,
            buffer: Vec::with_capacity(BUFFER),
            len: 0,
            frames: 0,
        }
    }

    /// The buffer, to append a block (or a header, or trailing chunks) to. Nothing reaches
    /// the sink before [`commit`](Self::commit) or [`sync`](Self::sync).
    pub(crate) fn buffer(&mut self) -> &mut Vec<u8> {
        &mut self.buffer
    }

    /// The sink's length as of the last buffer that reached it.
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// Ends a block: with it the writer holds `frames` frames. The buffer goes to the sink
    /// once it is full.
    pub(crate) fn commit(&mut self, frames: u64) -> io::Result<()> {
        if self.buffer.len() >= BUFFER {
            self.sync(frames)
        } else {
            Ok(())
        }
    }

    /// Hands the buffer to the sink, which then holds `frames` frames.
    pub(crate) fn sync(&mut self, frames: u64) -> io::Result<()> {
        self.sink.write_all(&self.buffer)?;
        self.len += self.buffer.len() as u64;
        self.frames = frames;
        self.buffer.clear();
        Ok(())
    }

    /// Drops the buffer and cuts the sink back to where the last complete buffer left it.
    /// Returns the frames the sink holds there, which is what the header must give even
    /// when the cut fails.
    pub(crate) fn roll_back(&mut self) -> u64 {
        self.buffer.clear();
        // The write that failed has the error to report. Bytes a failed cut leaves are
        // overwritten by the next block, or lie past the end the header gives.
        let _ = self.sink.truncate(self.len);
        let _ = self.sink.seek(SeekFrom::Start(self.len));
        self.frames
    }

    /// Overwrites the start of the sink with `header` (the same length as the one already
    /// there), returns to the end and flushes. The buffer isn't written: [`sync`] first.
    ///
    /// [`sync`]: Self::sync
    pub(crate) fn rewrite_header(&mut self, header: &[u8]) -> io::Result<()> {
        self.sink.seek(SeekFrom::Start(0))?;
        let written = self.sink.write_all(header);
        self.sink.seek(SeekFrom::Start(self.len))?;
        written?;
        self.sink.flush()
    }

    /// Moves the end of the sink `bytes` further without writing them (a sparse file).
    #[cfg(all(test, unix))]
    pub(crate) fn skip(&mut self, bytes: u64) -> io::Result<()> {
        self.sync(self.frames)?;
        self.len = self.sink.seek(SeekFrom::Current(bytes as i64))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_that_fails_part_way_leaves_the_file_it_would_have_replaced() {
        let dir = std::env::temp_dir().join(format!("nova-audio-io-whole-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("take.wav");
        std::fs::write(&path, b"the old take").unwrap();

        let failed = replace_file(&path, |out| {
            out.write_all(b"half of the new")?;
            out.flush()?;
            Err(io::Error::new(io::ErrorKind::StorageFull, "disk full"))
        });
        assert_eq!(failed.unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert_eq!(std::fs::read(&path).unwrap(), b"the old take");

        replace_file(&path, |out| out.write_all(b"the new take")).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"the new take");
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["take.wav"], "no temporary file stays behind");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::io::{self, Cursor, Seek, SeekFrom, Write};
    use std::sync::{Arc, Mutex};

    use super::Sink;

    /// A disk with room for `capacity` bytes: writing inside them works, growing past
    /// them fails part-way, as a full disk does. Clones share the bytes, so a test keeps
    /// one to read what the writer left.
    #[derive(Clone)]
    pub(crate) struct FullDisk {
        file: Arc<Mutex<Cursor<Vec<u8>>>>,
        capacity: usize,
        /// Cutting the file back fails.
        stuck: bool,
    }

    impl FullDisk {
        pub(crate) fn with_room_for(capacity: usize) -> Self {
            Self {
                file: Arc::default(),
                capacity,
                stuck: false,
            }
        }

        /// The same disk, but a file on it can't be cut back.
        pub(crate) fn that_cannot_truncate(self) -> Self {
            Self {
                stuck: true,
                ..self
            }
        }

        pub(crate) fn bytes(&self) -> Vec<u8> {
            self.file.lock().unwrap().get_ref().clone()
        }
    }

    impl Write for FullDisk {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let mut file = self.file.lock().unwrap();
            let room = self.capacity.saturating_sub(file.position() as usize);
            if room == 0 && !bytes.is_empty() {
                return Err(io::Error::new(io::ErrorKind::StorageFull, "disk full"));
            }
            file.write(&bytes[..bytes.len().min(room)])
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Seek for FullDisk {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.file.lock().unwrap().seek(to)
        }
    }

    impl Sink for FullDisk {
        fn truncate(&mut self, len: u64) -> io::Result<()> {
            if self.stuck {
                return Err(io::Error::other("can't truncate"));
            }
            self.file.lock().unwrap().get_mut().truncate(len as usize);
            Ok(())
        }
    }
}
