use crate::config::Config;
use crate::recorder::Health;
use axum::{extract::Request, middleware::Next, response::Response};
use metrics_exporter_prometheus::{Matcher, PrometheusBuilder};
use miette::{Context, IntoDiagnostic};
use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{debug, trace};

pub(crate) const METRIC_BUILD_INFO: &str = "satori_agent_build_info";
pub(crate) const METRIC_DISK_USAGE_BYTES: &str = "satori_agent_disk_usage_bytes";
pub(crate) const METRIC_SEGMENTS: &str = "satori_agent_segments";
pub(crate) const METRIC_STREAM_CONNECTED: &str = "satori_agent_stream_connected";
pub(crate) const METRIC_STREAM_RECONNECTS_TOTAL: &str = "satori_agent_stream_reconnects_total";
pub(crate) const METRIC_STREAM_ERRORS_TOTAL: &str = "satori_agent_stream_errors_total";
pub(crate) const METRIC_STREAM_LAST_DATA_TIMESTAMP_SECONDS: &str =
    "satori_agent_stream_last_data_timestamp_seconds";
pub(crate) const METRIC_STREAM_LAST_SEGMENT_TIMESTAMP_SECONDS: &str =
    "satori_agent_stream_last_segment_timestamp_seconds";
pub(crate) const METRIC_INPUT_PACKETS_TOTAL: &str = "satori_agent_input_packets_total";
pub(crate) const METRIC_INPUT_BYTES_TOTAL: &str = "satori_agent_input_bytes_total";
pub(crate) const METRIC_SEGMENT_WRITE_ERRORS_TOTAL: &str =
    "satori_agent_segment_write_errors_total";
pub(crate) const METRIC_JPEG_FRAMES_TOTAL: &str = "satori_agent_jpeg_frames_total";
pub(crate) const METRIC_JPEG_FRAMES_DROPPED_TOTAL: &str = "satori_agent_jpeg_frames_dropped_total";
pub(crate) const METRIC_JPEG_ENCODE_DURATION_SECONDS: &str =
    "satori_agent_jpeg_encode_duration_seconds";
pub(crate) const METRIC_HTTP_REQUESTS_TOTAL: &str = "satori_agent_http_requests_total";
pub(crate) const METRIC_HTTP_REQUEST_DURATION_SECONDS: &str =
    "satori_agent_http_request_duration_seconds";

/// Buckets for snapshot encoding latency.
///
/// Explicit buckets are required: without them the exporter renders histograms
/// as Prometheus summaries, whose quantiles cannot be aggregated.
const JPEG_ENCODE_BUCKETS: &[f64] = &[0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.25, 0.5, 1.0];

/// Buckets for HTTP handler latency.
const HTTP_REQUEST_BUCKETS: &[f64] = &[0.001, 0.005, 0.01, 0.05, 0.1, 0.5, 1.0, 5.0];

pub(super) fn init(address: SocketAddr) -> miette::Result<()> {
    let builder = PrometheusBuilder::new()
        .with_http_listener(address)
        .set_buckets_for_metric(
            Matcher::Full(METRIC_JPEG_ENCODE_DURATION_SECONDS.to_string()),
            JPEG_ENCODE_BUCKETS,
        )
        .into_diagnostic()
        .wrap_err("Failed to configure histogram buckets")?
        .set_buckets_for_metric(
            Matcher::Full(METRIC_HTTP_REQUEST_DURATION_SECONDS.to_string()),
            HTTP_REQUEST_BUCKETS,
        )
        .into_diagnostic()
        .wrap_err("Failed to configure histogram buckets")?;

    builder
        .install()
        .into_diagnostic()
        .wrap_err("Failed to start prometheus metrics exporter")?;

    metrics::describe_gauge!(
        METRIC_BUILD_INFO,
        "Build information for this agent, with the value always 1"
    );

    metrics::describe_gauge!(
        METRIC_DISK_USAGE_BYTES,
        metrics::Unit::Bytes,
        "Disk usage of this camera's output video directory"
    );

    metrics::describe_gauge!(
        METRIC_SEGMENTS,
        metrics::Unit::Count,
        "Number of MPEG-TS segments currently listed in the playlist"
    );

    metrics::describe_gauge!(
        METRIC_STREAM_CONNECTED,
        metrics::Unit::Count,
        "Whether the agent is connected to its camera (1) or not (0)"
    );

    metrics::describe_counter!(
        METRIC_STREAM_RECONNECTS_TOTAL,
        metrics::Unit::Count,
        "Number of times the agent has (re)opened its camera input, labelled by reason"
    );

    metrics::describe_counter!(
        METRIC_STREAM_ERRORS_TOTAL,
        metrics::Unit::Count,
        "Number of pipeline errors, labelled by the stage they occurred in"
    );

    metrics::describe_gauge!(
        METRIC_STREAM_LAST_DATA_TIMESTAMP_SECONDS,
        metrics::Unit::Seconds,
        "Unix timestamp of the last packet received from the camera"
    );

    metrics::describe_gauge!(
        METRIC_STREAM_LAST_SEGMENT_TIMESTAMP_SECONDS,
        metrics::Unit::Seconds,
        "Unix timestamp of the last change to the HLS playlist, indicating the last segment written"
    );

    metrics::describe_counter!(
        METRIC_INPUT_PACKETS_TOTAL,
        metrics::Unit::Count,
        "Number of packets read from the camera"
    );

    metrics::describe_counter!(
        METRIC_INPUT_BYTES_TOTAL,
        metrics::Unit::Bytes,
        "Number of bytes read from the camera"
    );

    metrics::describe_counter!(
        METRIC_SEGMENT_WRITE_ERRORS_TOTAL,
        metrics::Unit::Count,
        "Number of packets the muxer failed to write"
    );

    metrics::describe_counter!(
        METRIC_JPEG_FRAMES_TOTAL,
        metrics::Unit::Count,
        "Number of JPEG snapshots produced for the /jpeg and /mjpeg endpoints"
    );

    metrics::describe_counter!(
        METRIC_JPEG_FRAMES_DROPPED_TOTAL,
        metrics::Unit::Count,
        "Number of video packets discarded before decoding because the snapshot queue was full"
    );

    metrics::describe_histogram!(
        METRIC_JPEG_ENCODE_DURATION_SECONDS,
        metrics::Unit::Seconds,
        "Time taken to scale and JPEG encode a snapshot"
    );

    metrics::describe_counter!(
        METRIC_HTTP_REQUESTS_TOTAL,
        metrics::Unit::Count,
        "Number of requests to HTTP endpoints, labelled by route and status"
    );

    metrics::describe_histogram!(
        METRIC_HTTP_REQUEST_DURATION_SECONDS,
        metrics::Unit::Seconds,
        "Time taken to produce a response for HTTP endpoints, labelled by route"
    );

    Ok(())
}

/// Records request count, status and latency for every HTTP route.
///
/// Paths are collapsed to a fixed set of labels so that segment filenames,
/// which are unbounded, cannot expand metric cardinality.
pub(super) async fn observe_request(request: Request, next: Next) -> Response {
    let route = route_label(request.uri().path());
    let started = Instant::now();

    let response = next.run(request).await;

    metrics::counter!(METRIC_HTTP_REQUESTS_TOTAL, "route" => route, "status" => response.status().as_u16().to_string())
        .increment(1);
    metrics::histogram!(METRIC_HTTP_REQUEST_DURATION_SECONDS, "route" => route)
        .record(started.elapsed().as_secs_f64());

    response
}

fn route_label(path: &str) -> &'static str {
    match path {
        "/player" => "/player",
        "/jpeg" => "/jpeg",
        "/mjpeg" => "/mjpeg",
        "/hls" => "/hls",
        "/healthz" => "/healthz",
        _ if path.starts_with("/hls/") => "/hls/",
        _ => "other",
    }
}

fn to_seconds(time: SystemTime) -> f64 {
    time.duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or_default()
}

#[tracing::instrument(skip_all)]
pub(super) async fn update_stream_metrics(
    health: &Health,
    playlist: &Path,
    stall_timeout: Duration,
) {
    let state = health.state(stall_timeout, SystemTime::now());

    metrics::gauge!(METRIC_STREAM_CONNECTED).set(if health.is_connected() { 1.0 } else { 0.0 });

    if let Some(last_data) = health.last_data() {
        metrics::gauge!(METRIC_STREAM_LAST_DATA_TIMESTAMP_SECONDS).set(to_seconds(last_data));
    }

    match tokio::fs::metadata(playlist).await {
        Ok(metadata) => {
            if let Ok(modified) = metadata.modified() {
                metrics::gauge!(METRIC_STREAM_LAST_SEGMENT_TIMESTAMP_SECONDS)
                    .set(to_seconds(modified));
            }
        }
        Err(error) => {
            debug!("Failed to stat playlist for the segment freshness metric: {error}");
        }
    }

    trace!("Stream state is {}", state.as_str());
}

#[tracing::instrument(skip_all)]
pub(super) async fn update_segment_count_metric(playlist: &Path) -> miette::Result<()> {
    let playlist = crate::utils::load_playlist_or_empty(playlist).await?;
    metrics::gauge!(METRIC_SEGMENTS).set(playlist.segments.len() as f64);

    Ok(())
}

#[tracing::instrument(skip_all)]
pub(super) fn update_disk_usage_metric(config: &Config) -> miette::Result<()> {
    let disk_usage = config.get_disk_usage().into_diagnostic()?;
    metrics::gauge!(METRIC_DISK_USAGE_BYTES).set(disk_usage as f64);

    Ok(())
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn routes_are_bounded() {
        assert_eq!(route_label("/player"), "/player");
        assert_eq!(route_label("/jpeg"), "/jpeg");
        assert_eq!(route_label("/mjpeg"), "/mjpeg");
        assert_eq!(route_label("/hls"), "/hls");
        assert_eq!(route_label("/healthz"), "/healthz");
        assert_eq!(route_label("/hls/2023-01-01T00_00_00+0000.ts"), "/hls/");
        assert_eq!(route_label("/unknown"), "other");
    }
}
