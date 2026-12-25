//! [`AudioIoError`]: what went wrong, and in which file.

use std::fmt;

/// An error from reading or writing audio: [what went wrong](Self::kind), and the
/// [file](Self::file) it happened in when there is one. Displays as `file: reason`.
#[derive(Debug)]
pub struct AudioIoError {
    file: Option<String>,
    kind: ErrorKind,
}

/// What went wrong reading or writing audio.
#[derive(Debug)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The file couldn't be opened, read or written.
    Io(std::io::Error),
    /// The file is damaged, or isn't a format its reader takes.
    Malformed(String),
    /// The file holds more audio than the limit allows.
    TooLong {
        /// The limit, in samples (frames × channels).
        max_samples: usize,
    },
    /// The format, encoder or reader can't hold what it was asked to: a channel count, a
    /// sample rate, a bit depth, a length.
    Unsupported(String),
    /// A codec library failed.
    Codec {
        /// The codec's name.
        codec: &'static str,
        /// The codec's own description of the failure.
        message: String,
    },
    /// A frame past the end of the audio.
    OutOfRange {
        /// The frame asked for.
        frame: u64,
    },
    /// A reading or writing thread couldn't start, or panicked.
    Thread(String),
    /// Recording stopped because of `source`. `completed` is how the file was left: the
    /// frames it was finished with, or the error that finishing it hit as well.
    Incomplete {
        /// The error that stopped recording.
        source: Box<AudioIoError>,
        /// Frames in the finished file, or why finishing it failed too.
        completed: Result<u64, Box<AudioIoError>>,
    },
}

impl AudioIoError {
    fn new(kind: ErrorKind) -> Self {
        Self { file: None, kind }
    }

    pub(crate) fn malformed(reason: impl Into<String>) -> Self {
        Self::new(ErrorKind::Malformed(reason.into()))
    }

    pub(crate) fn unsupported(reason: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unsupported(reason.into()))
    }

    pub(crate) fn too_long(max_samples: usize) -> Self {
        Self::new(ErrorKind::TooLong { max_samples })
    }

    #[cfg_attr(
        not(any(feature = "opus", feature = "vorbis-encoder", feature = "mp3-encoder")),
        expect(dead_code, reason = "only the optional codecs report through it")
    )]
    pub(crate) fn codec(codec: &'static str, error: impl fmt::Display) -> Self {
        Self::new(ErrorKind::Codec {
            codec,
            message: error.to_string(),
        })
    }

    pub(crate) fn out_of_range(frame: u64) -> Self {
        Self::new(ErrorKind::OutOfRange { frame })
    }

    pub(crate) fn thread(reason: impl Into<String>) -> Self {
        Self::new(ErrorKind::Thread(reason.into()))
    }

    pub(crate) fn incomplete(source: AudioIoError, completed: Result<u64, AudioIoError>) -> Self {
        Self::new(ErrorKind::Incomplete {
            source: Box::new(source),
            completed: completed.map_err(Box::new),
        })
    }

    /// The error for a file a decoder panicked on.
    pub(crate) fn damaged(file: &str) -> Self {
        Self::malformed("damaged file (the decoder failed on it)").in_file(file)
    }

    /// Names the file, unless the error already names one.
    pub(crate) fn in_file(mut self, file: impl fmt::Display) -> Self {
        if self.file.is_none() && !matches!(self.kind, ErrorKind::Incomplete { .. }) {
            self.file = Some(file.to_string());
        }
        self
    }

    /// What went wrong.
    pub fn kind(&self) -> &ErrorKind {
        &self.kind
    }

    /// The file it went wrong in: a path as given, or `memory` for bytes in memory.
    pub fn file(&self) -> Option<&str> {
        self.file.as_deref()
    }
}

impl From<std::io::Error> for AudioIoError {
    fn from(error: std::io::Error) -> Self {
        Self::new(ErrorKind::Io(error))
    }
}

impl From<symphonia::core::errors::Error> for AudioIoError {
    fn from(error: symphonia::core::errors::Error) -> Self {
        use symphonia::core::errors::Error;
        match error {
            Error::IoError(error) => error.into(),
            Error::Unsupported(_) | Error::LimitError(_) => Self::unsupported(error.to_string()),
            _ => Self::malformed(error.to_string()),
        }
    }
}

impl fmt::Display for AudioIoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(file) = &self.file {
            write!(f, "{file}: ")?;
        }
        self.kind.fmt(f)
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::Malformed(reason) | Self::Unsupported(reason) | Self::Thread(reason) => {
                f.write_str(reason)
            }
            Self::TooLong { max_samples } => write!(f, "longer than {max_samples} samples"),
            Self::Codec { codec, message } => write!(f, "{codec}: {message}"),
            Self::OutOfRange { frame } => write!(f, "frame {frame} is out of range"),
            Self::Incomplete {
                source,
                completed: Ok(frames),
            } => write!(f, "{source} (the file keeps the first {frames} frames)"),
            Self::Incomplete {
                source,
                completed: Err(error),
            } => write!(f, "{source}; {error}"),
        }
    }
}

impl std::error::Error for AudioIoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            ErrorKind::Io(error) => Some(error),
            ErrorKind::Incomplete { source, .. } => Some(&**source),
            _ => None,
        }
    }
}

/// Naming the file on the way out of a function that knows it.
pub(crate) trait InFile<T> {
    fn in_file(self, file: impl fmt::Display) -> Result<T, AudioIoError>;
}

impl<T, E: Into<AudioIoError>> InFile<T> for Result<T, E> {
    fn in_file(self, file: impl fmt::Display) -> Result<T, AudioIoError> {
        self.map_err(|error| error.into().in_file(file))
    }
}
