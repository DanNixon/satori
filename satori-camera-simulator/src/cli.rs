use clap::{Parser, ValueEnum};
use std::{fmt, net::SocketAddr, str::FromStr};

/// Smallest supported frame dimension. Smaller frames would make the rendered
/// overlay unreadable.
pub const MIN_DIMENSION: u32 = 64;

/// Largest supported frame dimension (8K UHD width).
pub const MAX_DIMENSION: u32 = 7680;

/// Video codec used to encode the simulated frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum VideoEncoding {
    /// H.264 / AVC (libx264).
    #[default]
    H264,
    /// H.265 / HEVC (libx265).
    H265,
}

impl fmt::Display for VideoEncoding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VideoEncoding::H264 => f.write_str("H.264"),
            VideoEncoding::H265 => f.write_str("H.265"),
        }
    }
}

/// Transport protocol used to serve the simulated stream.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum StreamFormat {
    /// Serve over RTSP.
    #[default]
    Rtsp,
    /// Serve over RTMP.
    Rtmp,
}

impl fmt::Display for StreamFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StreamFormat::Rtsp => f.write_str("RTSP"),
            StreamFormat::Rtmp => f.write_str("RTMP"),
        }
    }
}

/// Frame dimensions of the simulated camera.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolution {
    pub width: u32,
    pub height: u32,
}

impl Resolution {
    /// Creates a resolution, rejecting odd or out-of-bounds dimensions.
    ///
    /// # Errors
    ///
    /// Returns an error if either dimension is odd (required for `YUV420p`),
    /// below [`MIN_DIMENSION`], or above [`MAX_DIMENSION`].
    pub fn new(width: u32, height: u32) -> Result<Self, ResolutionError> {
        for (name, value) in [("width", width), ("height", height)] {
            if value % 2 != 0 {
                return Err(ResolutionError::OddDimension { name, value });
            }
            if !(MIN_DIMENSION..=MAX_DIMENSION).contains(&value) {
                return Err(ResolutionError::OutOfRange { name, value });
            }
        }
        Ok(Self { width, height })
    }
}

/// Error returned when a [`Resolution`] is invalid.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ResolutionError {
    #[error("invalid resolution format, expected <WIDTH>x<HEIGHT> (e.g. 2560x1920)")]
    InvalidFormat,
    #[error("invalid {part} dimension, expected a number")]
    InvalidNumber { part: &'static str },
    #[error("{name} dimension {value} is odd, even dimensions are required for YUV420p")]
    OddDimension { name: &'static str, value: u32 },
    #[error("{name} dimension {value} is out of bounds ({MIN_DIMENSION}..={MAX_DIMENSION})")]
    OutOfRange { name: &'static str, value: u32 },
}

impl FromStr for Resolution {
    type Err = ResolutionError;

    /// Parses a `<WIDTH>x<HEIGHT>` resolution string, e.g. `2560x1920`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (width, height) = s.split_once('x').ok_or(ResolutionError::InvalidFormat)?;
        let width = width
            .parse()
            .map_err(|_| ResolutionError::InvalidNumber { part: "width" })?;
        let height = height
            .parse()
            .map_err(|_| ResolutionError::InvalidNumber { part: "height" })?;
        Self::new(width, height)
    }
}

impl fmt::Display for Resolution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

/// Command line interface for the camera simulator.
#[derive(Clone, Debug, Parser)]
#[command(
    author,
    version = satori_common::version!(),
    about = "Simulate a camera emitting a synthetic video stream of the current time"
)]
pub struct Cli {
    /// Video codec used to encode the stream
    #[arg(long, env = "ENCODING", default_value = "h264", value_enum)]
    pub encoding: VideoEncoding,

    /// Transport protocol used to serve the stream
    #[arg(long, env = "STREAM_FORMAT", default_value = "rtsp", value_enum)]
    pub format: StreamFormat,

    /// Frame dimensions as <WIDTH>x<HEIGHT>
    #[arg(long, env = "RESOLUTION", default_value = "2560x1920")]
    pub resolution: Resolution,

    /// Target frames per second
    #[arg(
        long,
        env = "FPS",
        default_value = "15",
        value_parser = clap::value_parser!(u32).range(1..=240)
    )]
    pub fps: u32,

    /// Address to listen on (defaults to 127.0.0.1:8554 for RTSP or
    /// 127.0.0.1:1935 for RTMP)
    #[arg(long, env = "LISTEN_ADDRESS")]
    pub address: Option<SocketAddr>,

    /// Stream path served as <app>/<stream>
    #[arg(long, env = "STREAM_PATH", default_value = "live/stream")]
    pub stream_path: String,

    /// Custom text overlay drawn on the video
    #[arg(long, env = "TEXT", default_value = "undefined")]
    pub text: String,
}

impl Cli {
    /// The address to bind the streaming server to, applying the
    /// per-format default when `--address` is omitted.
    pub fn listen_address(&self) -> SocketAddr {
        match self.address {
            Some(address) => address,
            None => {
                let default = match self.format {
                    StreamFormat::Rtsp => "127.0.0.1:8554",
                    StreamFormat::Rtmp => "127.0.0.1:1935",
                };
                default.parse().expect("default listen address is valid")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_defines_valid_args() {
        Cli::command().debug_assert();
    }

    #[test]
    fn formats_display_names() {
        assert_eq!(VideoEncoding::H264.to_string(), "H.264");
        assert_eq!(VideoEncoding::H265.to_string(), "H.265");
        assert_eq!(StreamFormat::Rtsp.to_string(), "RTSP");
        assert_eq!(StreamFormat::Rtmp.to_string(), "RTMP");
    }

    #[test]
    fn parses_default_resolution() {
        let cli = Cli::parse_from(["satori-camera-simulator"]);
        assert_eq!(cli.resolution, Resolution::new(2560, 1920).unwrap());
        assert_eq!(cli.encoding, VideoEncoding::H264);
        assert_eq!(cli.format, StreamFormat::Rtsp);
        assert_eq!(cli.fps, 15);
        assert_eq!(cli.stream_path, "live/stream");
        assert_eq!(cli.text, "undefined");
        assert_eq!(cli.listen_address(), "127.0.0.1:8554".parse().unwrap());
    }

    #[test]
    fn parses_custom_text() {
        let cli = Cli::parse_from(["satori-camera-simulator", "--text", "Front Door"]);
        assert_eq!(cli.text, "Front Door");
    }

    #[test]
    fn parses_custom_arguments() {
        let cli = Cli::parse_from([
            "satori-camera-simulator",
            "--encoding",
            "h265",
            "--format",
            "rtmp",
            "--resolution",
            "1280x720",
            "--fps",
            "30",
            "--address",
            "0.0.0.0:1936",
            "--stream-path",
            "cam/front",
        ]);
        assert_eq!(cli.encoding, VideoEncoding::H265);
        assert_eq!(cli.format, StreamFormat::Rtmp);
        assert_eq!(cli.resolution, Resolution::new(1280, 720).unwrap());
        assert_eq!(cli.fps, 30);
        assert_eq!(cli.listen_address(), "0.0.0.0:1936".parse().unwrap());
        assert_eq!(cli.stream_path, "cam/front");
    }

    #[test]
    fn rtmp_default_listen_address() {
        let cli = Cli::parse_from(["satori-camera-simulator", "--format", "rtmp"]);
        assert_eq!(cli.listen_address(), "127.0.0.1:1935".parse().unwrap());
    }

    #[test]
    fn rejects_invalid_resolution_formats() {
        assert!("2560".parse::<Resolution>().is_err());
        assert!("2560x".parse::<Resolution>().is_err());
        assert!("axb".parse::<Resolution>().is_err());
        assert!("2560x1920x100".parse::<Resolution>().is_err());
    }

    #[test]
    fn rejects_odd_dimensions() {
        assert!(matches!(
            "2561x1920".parse::<Resolution>(),
            Err(ResolutionError::OddDimension {
                name: "width",
                value: 2561
            })
        ));
        assert!(matches!(
            "2560x1921".parse::<Resolution>(),
            Err(ResolutionError::OddDimension {
                name: "height",
                value: 1921
            })
        ));
    }

    #[test]
    fn rejects_out_of_bounds_dimensions() {
        assert!(matches!(
            "62x64".parse::<Resolution>(),
            Err(ResolutionError::OutOfRange {
                name: "width",
                value: 62
            })
        ));
        assert!(matches!(
            "2560x8192".parse::<Resolution>(),
            Err(ResolutionError::OutOfRange {
                name: "height",
                value: 8192
            })
        ));
    }
}
