use miette::{Context, IntoDiagnostic, miette};
use serde::Deserialize;
use serde_with::{DurationSeconds, serde_as};
use std::{collections::BTreeMap, path::Path, path::PathBuf, time::Duration};
use url::Url;

const DEFAULT_MAX_RECONNECT_DELAY: Duration = Duration::from_secs(60);
const DEFAULT_STALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Loads and validates the agent configuration.
///
/// # Errors
///
/// Returns a diagnostic error if the file cannot be read or parsed, or if it
/// uses a key that has been replaced by a protocol-neutral equivalent.
pub(crate) fn load(path: &Path) -> miette::Result<Config> {
    let contents = std::fs::read_to_string(path)
        .into_diagnostic()
        .wrap_err("Failed to read config file")?;

    let document: toml::Value = toml::from_str(&contents)
        .into_diagnostic()
        .wrap_err("Failed to parse config file")?;

    check_removed_keys(&document)?;

    toml::from_str(&contents)
        .into_diagnostic()
        .wrap_err("Failed to parse config file")
}

/// Produces an actionable error for keys that no longer exist, rather than the
/// generic "unknown field" message serde would produce.
fn check_removed_keys(document: &toml::Value) -> miette::Result<()> {
    let mut problems = Vec::new();

    if document.get("ffmpeg_restart_delay").is_some() {
        problems.push("`ffmpeg_restart_delay` has been renamed to `reconnect_delay`");
    }

    if document
        .get("stream")
        .and_then(toml::Value::as_table)
        .is_some_and(|stream| stream.contains_key("ffmpeg_input_args"))
    {
        problems.push(
            "`stream.ffmpeg_input_args` has been replaced by `stream.input_options`, \
             a table of libav input options (for example `timeout = \"5000000\"`)",
        );
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(miette!(problems.join("\n")))
    }
}

#[serde_as]
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) video_directory: PathBuf,

    pub(crate) stream: StreamConfig,

    /// Delay before the first reconnect attempt following a capture failure.
    #[serde_as(as = "DurationSeconds<u64>")]
    pub(crate) reconnect_delay: Duration,

    #[serde_as(as = "Option<DurationSeconds<u64>>")]
    #[serde(default)]
    max_reconnect_delay: Option<Duration>,

    #[serde_as(as = "Option<DurationSeconds<u64>>")]
    #[serde(default)]
    stall_timeout: Option<Duration>,
}

impl Config {
    pub(crate) fn max_reconnect_delay(&self) -> Duration {
        self.max_reconnect_delay
            .unwrap_or(DEFAULT_MAX_RECONNECT_DELAY)
    }

    pub(crate) fn stall_timeout(&self) -> Duration {
        self.stall_timeout.unwrap_or(DEFAULT_STALL_TIMEOUT)
    }

    pub(crate) fn get_disk_usage(&self) -> std::io::Result<u64> {
        crate::utils::get_size(&self.video_directory)
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StreamConfig {
    pub(crate) url: Url,

    /// Duration in seconds of a HLS segment.
    pub(crate) hls_segment_time: i32,

    /// Number of HLS segments to retain.
    pub(crate) hls_retained_segment_count: i32,

    /// Options passed to the demuxer when opening the input, such as
    /// `timeout` or `rtsp_transport`.
    #[serde(default)]
    pub(crate) input_options: BTreeMap<String, String>,

    /// Generate presentation timestamps for streams that do not carry them.
    #[serde(default = "default_true")]
    pub(crate) generate_pts: bool,

    /// Discard corrupt packets instead of passing them to the muxer.
    #[serde(default = "default_true")]
    pub(crate) discard_corrupt: bool,

    /// Request low latency decoding when producing snapshots.
    #[serde(default = "default_true")]
    pub(crate) low_delay: bool,

    /// Allow experimental codec compliance when decoding for snapshots.
    #[serde(default)]
    pub(crate) strict_experimental: bool,

    /// How to handle negative timestamps before muxing. Left to libav's
    /// default (`auto`) when omitted.
    #[serde(default)]
    pub(crate) avoid_negative_ts: Option<AvoidNegativeTs>,
}

/// Accepted values for libav's `avoid_negative_ts` muxer option.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AvoidNegativeTs {
    Auto,
    Disabled,
    MakeNonNegative,
    MakeZero,
}

impl AvoidNegativeTs {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            AvoidNegativeTs::Auto => "auto",
            AvoidNegativeTs::Disabled => "disabled",
            AvoidNegativeTs::MakeNonNegative => "make_non_negative",
            AvoidNegativeTs::MakeZero => "make_zero",
        }
    }
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod test {
    use super::*;

    const VALID: &str = r#"
video_directory = "/mnt/video/camera"
reconnect_delay = 5

[stream]
url = "rtsp://user:pass@example.com/live"
hls_segment_time = 6
hls_retained_segment_count = 14400
"#;

    fn parse(contents: &str) -> miette::Result<Config> {
        let document: toml::Value = toml::from_str(contents).unwrap();
        check_removed_keys(&document)?;
        toml::from_str(contents).into_diagnostic()
    }

    #[test]
    fn parses_minimal_config() {
        let config = parse(VALID).unwrap();

        assert_eq!(config.video_directory, PathBuf::from("/mnt/video/camera"));
        assert_eq!(config.reconnect_delay, Duration::from_secs(5));
        assert_eq!(config.stream.hls_segment_time, 6);
        assert_eq!(config.stream.hls_retained_segment_count, 14400);
        assert!(config.stream.input_options.is_empty());
    }

    #[test]
    fn applies_optional_defaults() {
        let config = parse(VALID).unwrap();

        assert_eq!(config.max_reconnect_delay(), Duration::from_secs(60));
        assert_eq!(config.stall_timeout(), Duration::from_secs(30));
    }

    #[test]
    fn parses_overridden_optional_values() {
        let config = parse(
            r#"
video_directory = "/mnt/video/camera"
reconnect_delay = 5
max_reconnect_delay = 120
stall_timeout = 90

[stream]
url = "rtsp://example.com/live"
hls_segment_time = 6
hls_retained_segment_count = 10
input_options = { timeout = "5000000", rtsp_transport = "tcp" }
generate_pts = false
discard_corrupt = false
low_delay = false
strict_experimental = true
avoid_negative_ts = "make_zero"
"#,
        )
        .unwrap();

        assert_eq!(config.max_reconnect_delay(), Duration::from_secs(120));
        assert_eq!(config.stall_timeout(), Duration::from_secs(90));
        assert_eq!(
            config.stream.avoid_negative_ts,
            Some(AvoidNegativeTs::MakeZero)
        );
        assert_eq!(
            config.stream.input_options.get("timeout").unwrap(),
            "5000000"
        );
        assert_eq!(
            config.stream.input_options.get("rtsp_transport").unwrap(),
            "tcp"
        );
        assert!(!config.stream.generate_pts);
        assert!(!config.stream.discard_corrupt);
        assert!(!config.stream.low_delay);
        assert!(config.stream.strict_experimental);
    }

    #[test]
    fn defaults_match_documented_camera_settings() {
        let config = parse(VALID).unwrap();

        assert!(config.stream.generate_pts);
        assert!(config.stream.discard_corrupt);
        assert!(config.stream.low_delay);
        assert!(!config.stream.strict_experimental);
        assert_eq!(config.stream.avoid_negative_ts, None);
    }

    #[test]
    fn rejects_renamed_restart_delay() {
        let error = parse(
            r#"
video_directory = "/mnt/video/camera"
ffmpeg_restart_delay = 5

[stream]
url = "rtsp://example.com/live"
hls_segment_time = 6
hls_retained_segment_count = 10
"#,
        )
        .err()
        .expect("expected a configuration error");

        assert!(error.to_string().contains("reconnect_delay"));
    }

    #[test]
    fn rejects_renamed_input_args() {
        let error = parse(
            r#"
video_directory = "/mnt/video/camera"
reconnect_delay = 5

[stream]
url = "rtsp://example.com/live"
ffmpeg_input_args = ["-fflags", "+genpts"]
hls_segment_time = 6
hls_retained_segment_count = 10
"#,
        )
        .err()
        .expect("expected a configuration error");

        assert!(error.to_string().contains("input_options"));
    }

    #[test]
    fn rejects_unknown_keys() {
        let error = parse(
            r#"
video_directory = "/mnt/video/camera"
reconnect_delay = 5
unexpected = true

[stream]
url = "rtsp://example.com/live"
hls_segment_time = 6
hls_retained_segment_count = 10
"#,
        )
        .err()
        .expect("expected a configuration error");

        assert!(error.to_string().contains("unexpected"));
    }
}
