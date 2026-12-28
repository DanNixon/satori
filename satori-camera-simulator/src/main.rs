mod cli;
mod encoder;
mod renderer;
mod server;

use crate::{cli::Cli, encoder::VideoEncoder, renderer::FrameRenderer, server::StreamingServer};
use clap::Parser;
use jiff::Timestamp;
use miette::{IntoDiagnostic, Result, WrapErr};
use std::{sync::Arc, time::Duration};
use tokio::time::{MissedTickBehavior, interval};
use tracing::{error, info};
use xiu_core::{hub::Hub, media::StreamKey, ring::DEFAULT_RING_CAPACITY};

/// Protocol label reported to the hub for streams produced by this process.
const SOURCE_PROTOCOL: &str = "internal";

/// Run the camera simulator.
///
/// Generates a synthetic video stream showing the current time and serves it
/// over RTSP or RTMP until interrupted.
#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt::init();
    // Keep FFmpeg/x264/x265 quiet apart from errors; progress messages from
    // the encoders would otherwise spam stderr on every run.
    ffmpeg_next::log::set_level(ffmpeg_next::log::Level::Error);

    let cli = Cli::parse();

    let stream_key = StreamKey::from_path(&cli.stream_path)
        .into_diagnostic()
        .wrap_err("invalid --stream-path, expected <app>/<stream>")?;

    let hub = Hub::new();
    let publisher = hub
        .publish(stream_key, SOURCE_PROTOCOL, DEFAULT_RING_CAPACITY, None)
        .await
        .into_diagnostic()
        .wrap_err("failed to publish simulated stream")?;
    let ring = Arc::clone(&publisher.stream.ring);

    let listen_address = cli.listen_address();
    let listener = server::bind_listener(listen_address).await?;
    let settings_line = format!(
        "{} {} {} {}fps",
        cli.resolution, cli.encoding, cli.format, cli.fps
    );
    let streaming_server =
        StreamingServer::start(cli.format, listener, Arc::clone(&hub), &cli.stream_path)?;
    info!(
        "simulated {} {} camera stream available at {}",
        cli.encoding, cli.format, streaming_server.url
    );

    let mut renderer = FrameRenderer::new(
        cli.resolution.width,
        cli.resolution.height,
        &cli.text,
        &settings_line,
    )
    .into_diagnostic()
    .wrap_err("failed to initialize frame renderer")?;
    let mut encoder = VideoEncoder::new(cli.encoding, cli.resolution, cli.fps, Arc::clone(&ring))
        .into_diagnostic()
        .wrap_err("failed to initialize video encoder")?;

    let mut ctrl_c = std::pin::pin!(tokio::signal::ctrl_c());
    let mut ticker = interval(Duration::from_nanos(1_000_000_000 / u64::from(cli.fps)));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

    let mut shutdown = false;
    while !shutdown {
        tokio::select! {
            _ = &mut ctrl_c => shutdown = true,
            _ = ticker.tick() => {
                renderer.render(Timestamp::now());
                let (y, u, v) = renderer.yuv_planes();
                match encoder.encode_frame(y, u, v) {
                    Ok(frames) => {
                        for frame in frames {
                            ring.push(frame);
                        }
                    }
                    Err(e) => {
                        error!("frame encoding failed, shutting down: {e}");
                        shutdown = true;
                    }
                }
            }
        }
    }

    info!("shutting down");
    match encoder.flush() {
        Ok(frames) => {
            for frame in frames {
                ring.push(frame);
            }
        }
        Err(e) => error!("encoder flush failed: {e}"),
    }
    streaming_server.shutdown().await;
    drop(publisher);
    Ok(())
}
