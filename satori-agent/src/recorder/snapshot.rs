use crate::config::Config;
use crate::o11y;
use crate::recorder::error::{ErrorKind, RecorderError, RecorderResult};
use bytes::Bytes;
use ffmpeg_next::{
    Dictionary, Error as FfmpegError, Rational, codec,
    codec::decoder::Opened,
    codec::encoder::video as video_encoder,
    codec::packet::Packet,
    color,
    error::EAGAIN,
    ffi as sys,
    format::Pixel,
    frame,
    software::scaling::{self, Flags as ScaleFlags},
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use tokio::sync::broadcast::Sender;
use tracing::warn;

/// Interval between snapshots published for the `/jpeg` and `/mjpeg` endpoints.
const SNAPSHOT_INTERVAL: Duration = Duration::from_secs(1);

/// Number of packets buffered between the capture and snapshot stages.
///
/// Bounded so that a slow decoder can never stall recording; overflow drops
/// packets up to the next keyframe.
pub(crate) const SNAPSHOT_QUEUE_CAPACITY: usize = 32;

/// Granularity of the cancellation check while no packets are arriving.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Minimum interval between snapshot error log entries.
const SNAPSHOT_ERROR_LOG_INTERVAL: Duration = Duration::from_secs(30);

/// The full-range pixel formats libav still uses for JPEG-style streams.
fn is_full_range_format(format: Pixel) -> bool {
    matches!(
        format,
        Pixel::YUVJ420P | Pixel::YUVJ422P | Pixel::YUVJ444P | Pixel::YUVJ440P | Pixel::YUVJ411P
    )
}

/// Decoder output geometry and colour range the snapshot pipeline is built for.
type SourceFormat = (Pixel, u32, u32, bool);

/// Scaler and JPEG encoder for one decoder output geometry.
struct SnapshotPipeline {
    source: SourceFormat,
    encoder: video_encoder::Encoder,
    scaler: scaling::Context,
    scaled: frame::Video,
}

/// Decodes video packets and publishes JPEG snapshots at [`SNAPSHOT_INTERVAL`].
pub(crate) struct SnapshotWorker {
    decoder: Opened,
    pipeline: Option<SnapshotPipeline>,
    decoded: frame::Video,
    last_snapshot: Option<Instant>,
    jpeg_tx: Sender<Bytes>,
}

impl SnapshotWorker {
    pub(crate) fn new(
        parameters: codec::Parameters,
        config: &Config,
        jpeg_tx: Sender<Bytes>,
    ) -> RecorderResult<Self> {
        let mut context =
            codec::Context::from_parameters(parameters).map_err(RecorderError::Decode)?;

        if config.stream.low_delay {
            context.set_flags(codec::Flags::LOW_DELAY);
        }
        if config.stream.strict_experimental {
            context.compliance(codec::Compliance::Experimental);
        }

        let id = context.id();
        let decoder = context
            .decoder()
            .open_as(id)
            .map_err(RecorderError::Decode)?;

        Ok(Self {
            decoder,
            pipeline: None,
            decoded: frame::Video::empty(),
            last_snapshot: None,
            jpeg_tx,
        })
    }

    /// Consumes packets until the capture stage ends or cancellation is requested.
    pub(crate) fn run(mut self, receiver: Receiver<Packet>, cancel: Arc<AtomicBool>) {
        let mut errors = ErrorThrottle::new(SNAPSHOT_ERROR_LOG_INTERVAL);

        loop {
            if cancel.load(Ordering::Relaxed) {
                break;
            }

            match receiver.recv_timeout(POLL_INTERVAL) {
                Ok(packet) => {
                    if let Err(error) = self.accept(packet) {
                        let kind = error.kind().unwrap_or(ErrorKind::Decode);
                        metrics::counter!(o11y::METRIC_STREAM_ERRORS_TOTAL, "kind" => kind.as_str())
                            .increment(1);
                        errors.log(error);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    fn accept(&mut self, packet: Packet) -> RecorderResult<()> {
        if let Err(error) = self.decoder.send_packet(&packet) {
            if !is_would_block(&error) {
                return Err(RecorderError::Decode(error));
            }

            self.drain()?;

            if let Err(error) = self.decoder.send_packet(&packet) {
                if !is_would_block(&error) {
                    return Err(RecorderError::Decode(error));
                }

                metrics::counter!(o11y::METRIC_JPEG_FRAMES_DROPPED_TOTAL).increment(1);
                return Ok(());
            }
        }

        self.drain()
    }

    fn drain(&mut self) -> RecorderResult<()> {
        loop {
            match self.decoder.receive_frame(&mut self.decoded) {
                Ok(()) => self.snapshot()?,
                Err(error) if is_would_block(&error) || matches!(error, FfmpegError::Eof) => break,
                Err(error) => return Err(RecorderError::Decode(error)),
            }
        }

        Ok(())
    }

    fn snapshot(&mut self) -> RecorderResult<()> {
        let due = match self.last_snapshot {
            None => true,
            Some(at) => at.elapsed() >= SNAPSHOT_INTERVAL,
        };
        if !due {
            return Ok(());
        }

        let full_range = matches!(self.decoded.color_range(), color::Range::JPEG)
            || (matches!(self.decoded.color_range(), color::Range::Unspecified)
                && is_full_range_format(self.decoded.format()));
        let source = (
            self.decoded.format(),
            self.decoded.width(),
            self.decoded.height(),
            full_range,
        );

        if self
            .pipeline
            .as_ref()
            .is_none_or(|pipeline| pipeline.source != source)
        {
            self.pipeline = Some(build_pipeline(source)?);
        }

        {
            let Some(pipeline) = self.pipeline.as_mut() else {
                return Ok(());
            };

            let started = Instant::now();

            pipeline
                .scaler
                .run(&self.decoded, &mut pipeline.scaled)
                .map_err(RecorderError::Encode)?;

            if let Err(error) = pipeline.encoder.send_frame(&pipeline.scaled) {
                return Err(RecorderError::Encode(error));
            }

            drain_encoder(&mut pipeline.encoder, &self.jpeg_tx)?;

            metrics::histogram!(o11y::METRIC_JPEG_ENCODE_DURATION_SECONDS)
                .record(started.elapsed().as_secs_f64());
        }

        self.last_snapshot = Some(Instant::now());

        Ok(())
    }
}

fn build_pipeline(source: SourceFormat) -> RecorderResult<SnapshotPipeline> {
    let (format, width, height, full_range) = source;

    let codec = codec::encoder::find_by_name("mjpeg")
        .ok_or(RecorderError::Encode(FfmpegError::EncoderNotFound))?;

    let mut context = codec::Context::new_with_codec(codec);
    context.set_time_base(Rational::new(1, 25));

    let mut video = context.encoder().video().map_err(RecorderError::Encode)?;
    video.set_width(width);
    video.set_height(height);
    // Use the modern YUV420P pixel format with an explicit full-range tag
    // instead of the deprecated YUVJ420P, which swscale warns about.
    video.set_format(Pixel::YUV420P);
    video.set_color_range(color::Range::JPEG);

    let encoder = video
        .open_with(Dictionary::new())
        .map_err(RecorderError::Encode)?;

    let mut scaler = scaling::Context::get(
        format,
        width,
        height,
        Pixel::YUV420P,
        width,
        height,
        ScaleFlags::FAST_BILINEAR,
    )
    .map_err(RecorderError::Encode)?;

    // Tell swscale the source range and convert into JPEG's full range, so
    // the snapshot's contrast matches the camera image.
    let result = unsafe {
        let coefficients = sys::sws_getCoefficients(sys::SWS_CS_DEFAULT);

        sys::sws_setColorspaceDetails(
            scaler.as_mut_ptr(),
            coefficients,
            i32::from(full_range),
            coefficients,
            1,
            0,
            1 << 16,
            1 << 16,
        )
    };
    if result < 0 {
        return Err(RecorderError::Encode(FfmpegError::from(result)));
    }

    let mut scaled = frame::Video::new(Pixel::YUV420P, width, height);
    scaled.set_color_range(color::Range::JPEG);

    Ok(SnapshotPipeline {
        source,
        encoder,
        scaler,
        scaled,
    })
}

fn drain_encoder(
    encoder: &mut video_encoder::Encoder,
    jpeg_tx: &Sender<Bytes>,
) -> RecorderResult<()> {
    loop {
        let mut packet = Packet::empty();

        match encoder.receive_packet(&mut packet) {
            Ok(()) => {
                if let Some(data) = packet.data() {
                    let snapshot = Bytes::copy_from_slice(data);

                    metrics::counter!(o11y::METRIC_JPEG_FRAMES_TOTAL).increment(1);

                    if jpeg_tx.send(snapshot).is_err() {
                        metrics::counter!(o11y::METRIC_JPEG_FRAMES_DROPPED_TOTAL).increment(1);
                    }
                }
            }
            Err(error) if is_would_block(&error) || matches!(error, FfmpegError::Eof) => break,
            Err(error) => return Err(RecorderError::Encode(error)),
        }
    }

    Ok(())
}

fn is_would_block(error: &FfmpegError) -> bool {
    matches!(error, FfmpegError::Other { errno } if *errno == EAGAIN)
}

/// Rate limits snapshot error logging.
///
/// A persistently failing stream would otherwise log once per packet; the
/// `satori_agent_stream_errors_total` counter carries the per-occurrence
/// signal instead.
struct ErrorThrottle {
    interval: Duration,
    last_logged: Option<Instant>,
    suppressed: usize,
}

impl ErrorThrottle {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            last_logged: None,
            suppressed: 0,
        }
    }

    fn log(&mut self, error: RecorderError) {
        if self
            .last_logged
            .is_some_and(|at| at.elapsed() < self.interval)
        {
            self.suppressed += 1;
            return;
        }

        let suppressed = std::mem::take(&mut self.suppressed);
        self.last_logged = Some(Instant::now());

        let suppressed = if suppressed == 0 {
            String::new()
        } else {
            format!(" ({suppressed} similar errors suppressed)")
        };

        match error.code() {
            Some(code) => warn!("Snapshot worker error: {error} (code {code}){suppressed}"),
            None => warn!("Snapshot worker error: {error}{suppressed}"),
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn suppresses_errors_within_the_interval() {
        let mut throttle = ErrorThrottle::new(Duration::from_secs(30));

        assert!(throttle.last_logged.is_none());

        throttle.log(RecorderError::Stalled);
        assert!(throttle.last_logged.is_some());
        assert_eq!(throttle.suppressed, 0);

        throttle.log(RecorderError::Stalled);
        throttle.log(RecorderError::Stalled);
        assert_eq!(throttle.suppressed, 2);
    }

    #[test]
    fn logs_again_once_the_interval_has_elapsed() {
        let mut throttle = ErrorThrottle::new(Duration::ZERO);

        throttle.log(RecorderError::Stalled);
        throttle.log(RecorderError::Stalled);

        assert_eq!(throttle.suppressed, 0);
    }
}
