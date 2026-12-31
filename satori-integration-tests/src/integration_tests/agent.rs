use satori_common::{OffsetTimestamp, SEGMENT_FILENAME_FORMAT, parse_m3u8_media_playlist};
use satori_testing_utils::CargoBinaryRunner;
use std::{
    io::Write,
    path::Path,
    time::{Duration, Instant},
};
use tempfile::{NamedTempFile, TempDir};

const CAMERA_ADDRESS: &str = "127.0.0.1:8555";
const CAMERA_URL: &str = "rtsp://127.0.0.1:8555/live/stream";
const AGENT_HTTP_ADDRESS: &str = "127.0.0.1:8002";
const AGENT_OBSERVABILITY_ADDRESS: &str = "127.0.0.1:9092";

const MPEG_TS_SYNC_BYTE: u8 = 0x47;
const MPEG_TS_PACKET_LENGTH: usize = 188;

#[tokio::test]
#[ignore]
async fn agent() {
    let video_directory = TempDir::new().unwrap();

    let mut camera = start_camera();

    let agent_config_file = {
        let contents = format!(
            indoc::indoc!(
                r#"
                video_directory = "{}"
                reconnect_delay = 2  # seconds
                stall_timeout = 20  # seconds

                [stream]
                url = "{}"
                hls_segment_time = 2  # seconds
                hls_retained_segment_count = 10
                "#
            ),
            video_directory.path().display(),
            CAMERA_URL,
        );

        let file = NamedTempFile::new().unwrap();
        file.as_file().write_all(contents.as_bytes()).unwrap();
        file
    };

    let mut agent = CargoBinaryRunner::new(
        "satori-agent".to_string(),
        vec![
            "--config".to_string(),
            agent_config_file.path().display().to_string(),
            "--http-server-address".to_string(),
            AGENT_HTTP_ADDRESS.to_string(),
            "--observability-address".to_string(),
            AGENT_OBSERVABILITY_ADDRESS.to_string(),
        ],
        vec![],
    );

    satori_testing_utils::wait_for_url(
        &format!("http://{AGENT_OBSERVABILITY_ADDRESS}"),
        Duration::from_secs(600),
    )
    .await
    .expect("agent should be running");

    let client = reqwest::Client::new();
    let health_url = format!("http://{AGENT_HTTP_ADDRESS}/healthz");

    let segments = wait_for_segments(video_directory.path(), Duration::from_secs(120)).await;
    let segment_before_camera_loss = segments.last().unwrap().clone();

    // Segment filenames must remain parseable by the event processor
    for segment in &segments {
        OffsetTimestamp::strptime(SEGMENT_FILENAME_FORMAT, segment)
            .unwrap_or_else(|error| panic!("segment filename {segment} should parse: {error}"));
    }

    // The playlist on disk must be a valid media playlist
    let on_disk = parse_m3u8_media_playlist(
        &std::fs::read(video_directory.path().join("stream.m3u8")).unwrap(),
    )
    .expect("playlist should parse");
    assert!(!on_disk.segments.is_empty());
    assert!(
        on_disk
            .segments
            .iter()
            .all(|segment| !segment.uri.starts_with("hls/")),
        "the on-disk playlist should use bare filenames"
    );

    // /hls serves the playlist with server-root relative URIs
    let response = client
        .get(format!("http://{AGENT_HTTP_ADDRESS}/hls"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .unwrap(),
        "application/vnd.apple.mpegurl"
    );

    let playlist = response.text().await.unwrap();
    assert!(playlist.starts_with("#EXTM3U"), "{playlist}");

    let uris: Vec<_> = playlist
        .lines()
        .filter(|line| line.ends_with(".ts"))
        .collect();
    assert!(!uris.is_empty(), "{playlist}");
    assert!(uris.iter().all(|uri| uri.starts_with("hls/")), "{playlist}");
    assert_eq!(
        playlist.matches("#EXTINF").count(),
        uris.len(),
        "every URI should have a duration"
    );

    // Segments must be fetchable and contain MPEG-TS
    let segment = segments.last().unwrap();
    let response = client
        .get(format!("http://{AGENT_HTTP_ADDRESS}/hls/{segment}"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);

    let bytes = response.bytes().await.unwrap();
    assert!(bytes.len() > MPEG_TS_PACKET_LENGTH);
    assert_eq!(bytes[0], MPEG_TS_SYNC_BYTE);
    assert_eq!(bytes[MPEG_TS_PACKET_LENGTH], MPEG_TS_SYNC_BYTE);

    // The raw playlist must remain reachable for consumers that resolve
    // segment filenames against it
    let response = client
        .get(format!("http://{AGENT_HTTP_ADDRESS}/hls/stream.m3u8"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert!(!response.text().await.unwrap().contains("hls/"));

    // Snapshots must be produced
    let jpeg = wait_for_jpeg(&client, Duration::from_secs(60)).await;
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    assert!(jpeg.len() > 2);

    // Health and metrics
    assert!(
        wait_for_status(
            &client,
            &health_url,
            reqwest::StatusCode::OK,
            Duration::from_secs(30)
        )
        .await
    );

    let metrics = client
        .get(format!("http://{AGENT_OBSERVABILITY_ADDRESS}/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    for metric in [
        "satori_agent_build_info",
        "satori_agent_segments",
        "satori_agent_disk_usage_bytes",
        "satori_agent_stream_connected",
        "satori_agent_stream_last_data_timestamp_seconds",
        "satori_agent_stream_last_segment_timestamp_seconds",
        "satori_agent_input_packets_total",
        "satori_agent_input_bytes_total",
        "satori_agent_jpeg_frames_total",
        "satori_agent_http_requests_total",
    ] {
        assert!(metrics.contains(metric), "missing metric {metric}");
    }
    assert!(
        !metrics.contains("ffmpeg_invocations"),
        "the ffmpeg metric should be gone"
    );

    // Losing the camera must be reported rather than hidden
    camera.stop();
    camera.wait().await;

    assert!(
        wait_for_status(
            &client,
            &health_url,
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
            Duration::from_secs(120)
        )
        .await,
        "health should report the camera loss"
    );

    // Pipeline errors must be reported, not hidden behind reconnect counts.
    assert!(
        wait_for_metric(
            &client,
            "satori_agent_stream_errors_total",
            Duration::from_secs(30)
        )
        .await,
        "stream errors should be reported after the camera is lost"
    );

    // ...and recording must resume when the camera returns
    let mut camera = start_camera();

    assert!(
        wait_for_status(
            &client,
            &health_url,
            reqwest::StatusCode::OK,
            Duration::from_secs(120)
        )
        .await,
        "the agent should recover when the camera returns"
    );

    wait_for_new_segment(
        video_directory.path(),
        &segment_before_camera_loss,
        Duration::from_secs(120),
    )
    .await;

    // An open /mjpeg viewer must not prevent the agent from shutting down.
    let viewer = client
        .get(format!("http://{AGENT_HTTP_ADDRESS}/mjpeg"))
        .send()
        .await
        .expect("the mjpeg endpoint should respond");

    agent.stop();
    let stopped = tokio::time::timeout(Duration::from_secs(60), agent.wait()).await;
    assert!(
        stopped.is_ok(),
        "the agent should shut down while an /mjpeg viewer is connected"
    );
    drop(viewer);

    camera.stop();
    camera.wait().await;
}

fn start_camera() -> CargoBinaryRunner {
    CargoBinaryRunner::new(
        "satori-camera-simulator".to_string(),
        vec![
            "--resolution".to_string(),
            "640x480".to_string(),
            "--fps".to_string(),
            "10".to_string(),
            "--address".to_string(),
            CAMERA_ADDRESS.to_string(),
        ],
        vec![],
    )
}

async fn wait_for_status(
    client: &reqwest::Client,
    url: &str,
    expected: reqwest::StatusCode,
    timeout: Duration,
) -> bool {
    let start = Instant::now();

    loop {
        if let Ok(response) = client.get(url).send().await
            && response.status() == expected
        {
            return true;
        }

        if start.elapsed() > timeout {
            return false;
        }

        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn wait_for_metric(client: &reqwest::Client, metric: &str, timeout: Duration) -> bool {
    let start = Instant::now();

    loop {
        if let Ok(response) = client
            .get(format!("http://{AGENT_OBSERVABILITY_ADDRESS}/metrics"))
            .send()
            .await
            && let Ok(body) = response.text().await
            && body.contains(metric)
        {
            return true;
        }

        if start.elapsed() > timeout {
            return false;
        }

        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn wait_for_jpeg(client: &reqwest::Client, timeout: Duration) -> Vec<u8> {
    let url = format!("http://{AGENT_HTTP_ADDRESS}/jpeg");
    let start = Instant::now();

    loop {
        if let Ok(response) = client.get(&url).send().await
            && response.status() == reqwest::StatusCode::OK
        {
            return response.bytes().await.unwrap().to_vec();
        }

        if start.elapsed() > timeout {
            panic!("timed out waiting for a JPEG snapshot");
        }

        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Waits until the playlist lists at least two completed segments, so that
/// retention and duration behaviour can be observed.
async fn wait_for_segments(directory: &Path, timeout: Duration) -> Vec<String> {
    let start = Instant::now();

    loop {
        if let Some(segments) = listed_segments(directory)
            && segments.len() >= 2
        {
            return segments;
        }

        if start.elapsed() > timeout {
            panic!("timed out waiting for segments");
        }

        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn listed_segments(directory: &Path) -> Option<Vec<String>> {
    let contents = std::fs::read(directory.join("stream.m3u8")).ok()?;
    let playlist = parse_m3u8_media_playlist(&contents).ok()?;

    Some(
        playlist
            .segments
            .iter()
            .map(|segment| segment.uri.clone())
            .collect(),
    )
}

/// Waits until a segment newer than `previous` is listed, proving that
/// recording resumed rather than that stale segments are still present.
async fn wait_for_new_segment(directory: &Path, previous: &str, timeout: Duration) {
    let start = Instant::now();

    loop {
        let resumed = listed_segments(directory).is_some_and(|segments| {
            segments
                .last()
                .is_some_and(|segment| segment.as_str() > previous)
        });

        if resumed {
            return;
        }

        if start.elapsed() > timeout {
            panic!("timed out waiting for recording to resume after {previous}");
        }

        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
