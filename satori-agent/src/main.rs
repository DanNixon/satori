mod config;
mod o11y;
mod recorder;
mod utils;

use axum::{
    Router,
    body::Body,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use bytes::{BufMut, Bytes};
use clap::Parser;
use futures::StreamExt;
use miette::{Context, IntoDiagnostic};
use recorder::Health;
use satori_common::OffsetTimestamp;
use serde::Deserialize;
use std::{
    fs,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use tokio::net::TcpListener;
use tokio::sync::broadcast::{Receiver, Sender, error::RecvError};
use tokio_stream::wrappers::BroadcastStream;
use tower_http::services::ServeDir;
use tracing::{error, info, warn};

type SharedImageData = Arc<Mutex<Option<Bytes>>>;

/// Interval between stream health metric refreshes.
const STREAM_METRICS_INTERVAL: Duration = Duration::from_secs(1);

/// Interval between storage metric refreshes.
const STORAGE_METRICS_INTERVAL: Duration = Duration::from_secs(30);

/// Upper bound on how long to wait for the HTTP server to finish handling
/// in-flight requests during shutdown.
const SERVER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

/// Run the camera agent.
///
/// Handles restreaming a single camera as HLS with history.
#[derive(Clone, Parser)]
#[command(
    author,
    version = satori_common::version!(),
)]
pub(crate) struct Cli {
    /// Path to configuration file
    #[arg(short, long, env = "CONFIG_FILE", value_name = "FILE")]
    config: PathBuf,

    /// Address to listen on for HTTP API endpoints
    #[clap(long, env = "HTTP_SERVER_ADDRESS", default_value = "127.0.0.1:8000")]
    http_server_address: SocketAddr,

    /// Address to listen on for observability/metrics endpoints
    #[clap(long, env = "OBSERVABILITY_ADDRESS", default_value = "127.0.0.1:9090")]
    observability_address: SocketAddr,
}

#[derive(Clone)]
struct AppContext {
    frame_image: SharedImageData,
    jpeg_multipart_tx: Sender<Bytes>,
    playlist_filename: PathBuf,
    health: Arc<Health>,
    stall_timeout: Duration,
    shutdown: tokio::sync::watch::Receiver<bool>,
}

#[tokio::main]
async fn main() -> miette::Result<()> {
    tracing_subscriber::fmt::init();

    let cli = Cli::parse();
    let config: config::Config = config::load(&cli.config)?;

    ffmpeg_next::log::set_level(ffmpeg_next::log::Level::Warning);

    info!(
        "FFmpeg libraries: avformat={}, avcodec={}, swscale={}",
        ffmpeg_next::format::version(),
        ffmpeg_next::codec::version(),
        ffmpeg_next::software::scaling::version(),
    );

    o11y::init(cli.observability_address)?;

    metrics::gauge!(o11y::METRIC_BUILD_INFO, "version" => satori_common::version!()).increment(1);

    // Create video output directory
    fs::create_dir_all(&config.video_directory)
        .into_diagnostic()
        .wrap_err("Failed to create output directory")?;

    let playlist_filename = recorder::playlist_filename(&config);

    // Channel for JPEG frames
    let (jpeg_tx, jpeg_rx) = tokio::sync::broadcast::channel(8);
    let health = Arc::new(Health::default());

    // Start recording
    let mut recorder = recorder::Recorder::new(config.clone(), health.clone(), jpeg_tx);
    recorder.start().await;

    // Configure HTTP server listener
    let listener = TcpListener::bind(&cli.http_server_address)
        .await
        .into_diagnostic()
        .wrap_err(format!(
            "Failed to bind API server to {}",
            cli.http_server_address
        ))?;

    // Configure HTTP server endpoints
    let frame_image = SharedImageData::default();
    let (jpeg_multipart_tx, _) = tokio::sync::broadcast::channel::<Bytes>(8);

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    let context = AppContext {
        frame_image: frame_image.clone(),
        jpeg_multipart_tx: jpeg_multipart_tx.clone(),
        playlist_filename: playlist_filename.clone(),
        health: health.clone(),
        stall_timeout: config.stall_timeout(),
        shutdown: shutdown_rx.clone(),
    };

    let app = Router::new()
        .route("/player", get(player_handler))
        .route("/jpeg", get(jpeg_handler))
        .route("/mjpeg", get(mjpeg_handler))
        .route("/hls", get(hls_handler))
        .route("/healthz", get(healthz_handler))
        .nest_service("/hls/", ServeDir::new(config.video_directory.clone()))
        .layer(axum::middleware::from_fn(o11y::observe_request))
        .with_state(context);

    // Start HTTP server
    info!("Starting HTTP server on {}", cli.http_server_address);
    let server = {
        let mut shutdown_rx = shutdown_rx.clone();
        tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.changed().await;
                })
                .await
            {
                error!("HTTP server error: {error}");
            }
        })
    };

    let snapshots = tokio::spawn(publish_snapshots(
        jpeg_rx,
        frame_image,
        jpeg_multipart_tx,
        shutdown_rx.clone(),
    ));
    let stream_metrics = tokio::spawn(refresh_stream_metrics(
        health.clone(),
        playlist_filename.clone(),
        config.clone(),
        shutdown_rx.clone(),
    ));
    let storage_metrics = tokio::spawn(refresh_storage_metrics(
        playlist_filename.clone(),
        config.clone(),
        shutdown_rx,
    ));

    shutdown_signal().await?;

    info!("Exiting");
    let _ = shutdown_tx.send(true);

    // Stop recording
    recorder.stop().await;

    // Stop server
    info!("Stopping HTTP server");
    match tokio::time::timeout(SERVER_SHUTDOWN_TIMEOUT, server).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => error!("HTTP server task failed: {error}"),
        Err(_) => {
            warn!("HTTP server did not shut down within {SERVER_SHUTDOWN_TIMEOUT:?}, abandoning it")
        }
    }
    let _ = snapshots.await;
    let _ = stream_metrics.await;
    let _ = storage_metrics.await;

    Ok(())
}

/// Resolves when the process should begin shutting down: on SIGINT or, on
/// Unix systems, SIGTERM.
async fn shutdown_signal() -> miette::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut interrupt = signal(SignalKind::interrupt())
            .into_diagnostic()
            .wrap_err("Failed to register a SIGINT handler")?;
        let mut terminate = signal(SignalKind::terminate())
            .into_diagnostic()
            .wrap_err("Failed to register a SIGTERM handler")?;

        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    }

    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c()
            .await
            .into_diagnostic()
            .wrap_err("Failed to register a signal handler")?;
    }

    Ok(())
}

/// Forwards decoded snapshots to the `/jpeg` and `/mjpeg` endpoints.
async fn publish_snapshots(
    mut jpeg_rx: Receiver<Bytes>,
    frame_image: SharedImageData,
    jpeg_multipart_tx: Sender<Bytes>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            received = jpeg_rx.recv() => {
                match received {
                    Ok(image) => {
                        let mut body = bytes::BytesMut::new();
                        body.put_slice(b"--frame\r\n");
                        body.put_slice(format!("{}: image/jpeg\r\n", header::CONTENT_TYPE).as_bytes());
                        body.put_slice(format!("{}: {}\r\n", header::CONTENT_LENGTH, image.len()).as_bytes());
                        body.put_slice(b"\r\n");
                        body.put_slice(&image);
                        let _ = jpeg_multipart_tx.send(body.into());

                        if let Ok(mut current) = frame_image.lock() {
                            *current = Some(image);
                        }
                    }
                    Err(RecvError::Lagged(missed)) => {
                        warn!("Skipped {missed} snapshot(s) for slow consumers");
                    }
                    Err(RecvError::Closed) => break,
                }
            }
            _ = shutdown.changed() => break,
        }
    }
}

async fn refresh_stream_metrics(
    health: Arc<Health>,
    playlist_filename: PathBuf,
    config: config::Config,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    let mut interval = tokio::time::interval(STREAM_METRICS_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = interval.tick() => {
                o11y::update_stream_metrics(&health, &playlist_filename, config.stall_timeout()).await;
            }
            _ = shutdown.changed() => break,
        }
    }
}

async fn refresh_storage_metrics(
    playlist_filename: PathBuf,
    config: config::Config,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    let mut interval = tokio::time::interval(STORAGE_METRICS_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = interval.tick() => {
                if let Err(error) = o11y::update_segment_count_metric(&playlist_filename).await {
                    warn!("Failed to update segment count metric: {error}");
                }

                let config = config.clone();
                match tokio::task::spawn_blocking(move || o11y::update_disk_usage_metric(&config)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => warn!("Failed to update disk usage metric: {error}"),
                    Err(error) => error!("Disk usage metric task failed: {error}"),
                }
            }
            _ = shutdown.changed() => break,
        }
    }
}

async fn player_handler(
    State(_ctx): State<AppContext>,
    Query(params): Query<HlsQueryParams>,
) -> Response {
    // Build query string for HLS endpoint
    let mut query_params = Vec::new();
    if let Some(since) = &params.since {
        query_params.push(format!("since={}", since.replace('+', "%2B")));
    }
    if let Some(until) = &params.until {
        query_params.push(format!("until={}", until.replace('+', "%2B")));
    }
    let query_string = if query_params.is_empty() {
        String::new()
    } else {
        format!("?{}", query_params.join("&"))
    };

    // Inject the query string into the HTML
    let html = include_str!("player.html").replace("'./hls'", &format!("'./hls{}'", query_string));
    Html(html).into_response()
}

async fn jpeg_handler(State(ctx): State<AppContext>) -> Response {
    match ctx.frame_image.lock() {
        Ok(frame_image) => match frame_image.as_ref() {
            Some(image) => ([(header::CONTENT_TYPE, "image/jpeg")], image.clone()).into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        },
        Err(error) => {
            error!("Frame image lock was poisoned: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn mjpeg_handler(State(ctx): State<AppContext>) -> Response {
    // End the stream when the agent shuts down. Otherwise an open viewer
    // would keep the connection, and therefore graceful shutdown, alive
    // forever, because the multipart sender outlives the shutdown signal.
    let mut shutdown = ctx.shutdown.clone();
    let stream = BroadcastStream::new(ctx.jpeg_multipart_tx.subscribe()).take_until(async move {
        let _ = shutdown.changed().await;
    });
    let body = Body::from_stream(stream);

    let response = (
        [(
            header::CONTENT_TYPE,
            "multipart/x-mixed-replace; boundary=frame",
        )],
        body,
    );
    response.into_response()
}

/// Reports whether the agent is actively recording, so that orchestrators can
/// tell a live process from one that has lost its camera.
async fn healthz_handler(State(ctx): State<AppContext>) -> Response {
    let state = ctx.health.state(ctx.stall_timeout, SystemTime::now());

    let status = if state.is_healthy() {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };

    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        format!("{}\n", state.as_str()),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct HlsQueryParams {
    /// Start timestamp in RFC3339 format
    since: Option<String>,

    /// End timestamp in RFC3339 format
    until: Option<String>,
}

async fn hls_handler(
    State(ctx): State<AppContext>,
    Query(params): Query<HlsQueryParams>,
) -> Response {
    let f = async || -> miette::Result<Response> {
        let mut playlist = utils::load_playlist_or_empty(&ctx.playlist_filename).await?;

        // Parse 'since' if provided
        let start = if let Some(since) = &params.since {
            Some(
                since
                    .parse::<OffsetTimestamp>()
                    .into_diagnostic()
                    .wrap_err(format!("Failed to parse 'since' timestamp: {since}"))?,
            )
        } else {
            None
        };

        // Parse 'until' if provided
        let end = if let Some(until) = &params.until {
            Some(
                until
                    .parse::<OffsetTimestamp>()
                    .into_diagnostic()
                    .wrap_err(format!("Failed to parse 'until' timestamp: {until}"))?,
            )
        } else {
            None
        };

        // Apply time filtering
        playlist = satori_common::filter_playlist_by_time(playlist, start, end)?;

        // Prefix "hls/" to all paths in playlist
        for segment in &mut playlist.segments {
            if !segment.uri.starts_with("hls/") {
                segment.uri = format!("hls/{}", segment.uri);
            }
        }

        let mut playlist_str = Vec::new();
        playlist.write_to(&mut playlist_str).into_diagnostic()?;

        let response = (
            [(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")],
            playlist_str,
        );
        Ok(response.into_response())
    };

    f().await.unwrap_or_else(|e| {
        error!("{e}");
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hls_query_params_deserialization() {
        // Test with 'since' parameter
        let query = "since=2022-12-30T18:10:00%2B00:00";
        let params: HlsQueryParams = serde_urlencoded::from_str(query).unwrap();
        assert!(params.since.is_some());
        assert!(params.until.is_none());

        // Test with 'until' parameter
        let query = "until=2022-12-30T18:10:00%2B00:00";
        let params: HlsQueryParams = serde_urlencoded::from_str(query).unwrap();
        assert!(params.since.is_none());
        assert!(params.until.is_some());

        // Test with both 'since' and 'until'
        let query = "since=2022-12-30T18:10:00%2B00:00&until=2022-12-30T18:20:00%2B00:00";
        let params: HlsQueryParams = serde_urlencoded::from_str(query).unwrap();
        assert!(params.since.is_some());
        assert!(params.until.is_some());

        // Test with no parameters
        let query = "";
        let params: HlsQueryParams = serde_urlencoded::from_str(query).unwrap();
        assert!(params.since.is_none());
        assert!(params.until.is_none());
    }
}
