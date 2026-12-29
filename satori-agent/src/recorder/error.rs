use ffmpeg_next::Error as FfmpegError;
use thiserror::Error;

/// The pipeline stage an error occurred in, used to label error metrics.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ErrorKind {
    Connect,
    Read,
    Write,
    Decode,
    Encode,
}

impl ErrorKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ErrorKind::Connect => "connect",
            ErrorKind::Read => "read",
            ErrorKind::Write => "write",
            ErrorKind::Decode => "decode",
            ErrorKind::Encode => "encode",
        }
    }
}

/// Failures encountered while capturing, muxing or snapshotting a camera stream.
#[derive(Debug, Error)]
pub(crate) enum RecorderError {
    #[error("failed to open input: {0}")]
    Open(#[source] FfmpegError),

    #[error("failed to read from input: {0}")]
    Read(#[source] FfmpegError),

    #[error("failed to write to output: {0}")]
    Write(#[source] FfmpegError),

    #[error("failed to decode frame: {0}")]
    Decode(#[source] FfmpegError),

    #[error("failed to encode snapshot: {0}")]
    Encode(#[source] FfmpegError),

    #[error("input contains no video stream")]
    NoVideoStream,

    #[error("no stream data received within the stall timeout")]
    Stalled,

    #[error("recording was interrupted")]
    Interrupted,
}

impl RecorderError {
    /// The underlying libav error code, when there is one.
    ///
    /// libav reports most failures as opaque negative codes whose `Display`
    /// rendering can be empty, so the code is worth surfacing alongside it.
    pub(crate) fn code(&self) -> Option<i32> {
        let error = match self {
            RecorderError::Open(error)
            | RecorderError::Read(error)
            | RecorderError::Write(error)
            | RecorderError::Decode(error)
            | RecorderError::Encode(error) => error,
            RecorderError::NoVideoStream | RecorderError::Stalled | RecorderError::Interrupted => {
                return None;
            }
        };

        Some((*error).into())
    }

    /// The pipeline stage this error belongs to, if it maps onto one.
    pub(crate) fn kind(&self) -> Option<ErrorKind> {
        match self {
            RecorderError::Open(_) => Some(ErrorKind::Connect),
            RecorderError::Read(_) => Some(ErrorKind::Read),
            RecorderError::Write(_) => Some(ErrorKind::Write),
            RecorderError::Decode(_) => Some(ErrorKind::Decode),
            RecorderError::Encode(_) => Some(ErrorKind::Encode),
            RecorderError::NoVideoStream | RecorderError::Stalled | RecorderError::Interrupted => {
                None
            }
        }
    }
}

pub(crate) type RecorderResult<T> = Result<T, RecorderError>;
