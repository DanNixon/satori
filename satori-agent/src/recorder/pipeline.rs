use crate::config::Config;
use crate::o11y;
use crate::recorder::error::{RecorderError, RecorderResult};
use crate::recorder::health::Health;
use crate::recorder::snapshot::{SNAPSHOT_QUEUE_CAPACITY, SnapshotWorker};
use bytes::Bytes;
use ffmpeg_next::{
    Dictionary, Error as FfmpegError, Rational, codec,
    codec::packet::{Flags as PacketFlags, Packet},
    ffi as sys,
    format::context::{Input, Output},
    media,
    util::interrupt,
};
use std::collections::HashMap;
use std::ffi::CString;
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::time::SystemTime;
use tokio::runtime::Handle;
use tokio::sync::broadcast::Sender;
use tracing::{info, warn};

/// A stream selected from the input for remuxing into the output.
struct SelectedStream {
    source_index: usize,
    parameters: codec::Parameters,
    time_base: Rational,
    frame_rate: Rational,
}

/// Fills in missing packet timestamps and keeps DTS strictly increasing.
///
/// Some inputs (notably the first packet of an RTSP stream) carry neither PTS
/// nor DTS, which libav's `genpts` flag cannot repair because it needs at
/// least one timestamp to extrapolate from. Handing such a packet to the HLS
/// muxer triggers a warning and breaks segment timing, so missing timestamps
/// are derived from the previous packet and duplicate DTS values are bumped
/// by one tick, mirroring what the `ffmpeg` CLI does.
struct TimestampFixer {
    last_dts: Option<i64>,
    default_duration: i64,
}

impl TimestampFixer {
    fn new(default_duration: i64) -> Self {
        Self {
            last_dts: None,
            default_duration: default_duration.max(1),
        }
    }

    fn fix(&mut self, packet: &mut Packet) {
        let duration = if packet.duration() > 0 {
            packet.duration()
        } else {
            self.default_duration
        };

        let mut dts = match (packet.pts(), packet.dts()) {
            (_, Some(dts)) => dts,
            (Some(pts), None) => pts,
            (None, None) => match self.last_dts {
                Some(last) => last + duration,
                None => 0,
            },
        };

        if let Some(last) = self.last_dts
            && dts <= last
        {
            dts = last + 1;
        }

        let pts = packet.pts().unwrap_or(dts).max(dts);
        packet.set_dts(Some(dts));
        packet.set_pts(Some(pts));
        self.last_dts = Some(dts);
    }
}

/// Estimated duration of one packet in stream time-base ticks.
fn default_duration_ticks(time_base: Rational, frame_rate: Rational) -> i64 {
    if time_base.numerator() <= 0
        || time_base.denominator() <= 0
        || frame_rate.numerator() <= 0
        || frame_rate.denominator() <= 0
    {
        return 1;
    }

    let ticks = i64::from(time_base.denominator()) * i64::from(frame_rate.denominator())
        / (i64::from(time_base.numerator()) * i64::from(frame_rate.numerator()));

    ticks.max(1)
}

/// Path of the playlist inside the video directory.
pub(crate) fn playlist_filename(config: &Config) -> PathBuf {
    config.video_directory.join("stream.m3u8")
}

/// Records a single capture attempt.
///
/// Opens the camera input, remuxes it into retained HLS segments and forwards
/// video packets to a snapshot worker. Runs on a blocking thread; the caller
/// owns reconnection.
pub(crate) fn run(
    config: &Config,
    cancel: Arc<AtomicBool>,
    stall: Arc<AtomicBool>,
    health: Arc<Health>,
    jpeg_tx: Sender<Bytes>,
    handle: Handle,
) -> RecorderResult<()> {
    let mut input = open_input(config, cancel.clone(), stall.clone())?;
    health.mark_connected(SystemTime::now());

    let selected = select_streams(&input)?;
    let video = selected
        .first()
        .ok_or(RecorderError::NoVideoStream)?
        .parameters
        .clone();

    info!("Recording {} stream(s) as HLS", selected.len());

    let (snapshot_tx, snapshot_rx) = mpsc::sync_channel(SNAPSHOT_QUEUE_CAPACITY);
    let worker_config = config.clone();
    let worker_cancel = cancel.clone();
    let worker =
        handle.spawn_blocking(
            move || match SnapshotWorker::new(video, &worker_config, jpeg_tx) {
                Ok(worker) => worker.run(snapshot_rx, worker_cancel),
                Err(error) => warn!("Failed to start snapshot worker: {error}"),
            },
        );

    let mut output = open_output(config)?;
    let stream_map = add_streams(&mut output, &selected)?;
    write_header(&mut output, config)?;

    let video_source_index = selected[0].source_index;
    let mut timestamp_fixers: HashMap<usize, TimestampFixer> = selected
        .iter()
        .map(|stream| {
            (
                stream.source_index,
                TimestampFixer::new(default_duration_ticks(stream.time_base, stream.frame_rate)),
            )
        })
        .collect();
    let result = capture(
        &mut input,
        &mut output,
        &stream_map,
        &mut timestamp_fixers,
        video_source_index,
        &snapshot_tx,
        &cancel,
        &stall,
        &health,
    );

    if let Err(error) = output.write_trailer() {
        warn!("Failed to finalise HLS playlist: {error}");
    }

    drop(worker);

    result
}

fn select_streams(input: &Input) -> RecorderResult<Vec<SelectedStream>> {
    let video = input
        .streams()
        .best(media::Type::Video)
        .ok_or(RecorderError::NoVideoStream)?;

    let mut selected = vec![SelectedStream {
        source_index: video.index(),
        parameters: video.parameters(),
        time_base: video.time_base(),
        frame_rate: video.avg_frame_rate(),
    }];

    if let Some(audio) = input.streams().best(media::Type::Audio) {
        selected.push(SelectedStream {
            source_index: audio.index(),
            parameters: audio.parameters(),
            time_base: audio.time_base(),
            frame_rate: audio.avg_frame_rate(),
        });
    }

    Ok(selected)
}

fn open_input(
    config: &Config,
    cancel: Arc<AtomicBool>,
    stall: Arc<AtomicBool>,
) -> RecorderResult<Input> {
    let mut options = Dictionary::new();
    for (key, value) in &config.stream.input_options {
        options.set(key, value);
    }

    let mut context = unsafe { sys::avformat_alloc_context() };
    if context.is_null() {
        return Err(RecorderError::Open(FfmpegError::Unknown));
    }

    let interrupt = interrupt::new(Box::new(move || {
        cancel.load(Ordering::Relaxed) || stall.load(Ordering::Relaxed)
    }));

    let mut flags = 0;
    if config.stream.generate_pts {
        flags |= sys::AVFMT_FLAG_GENPTS;
    }
    if config.stream.discard_corrupt {
        flags |= sys::AVFMT_FLAG_DISCARD_CORRUPT;
    }

    // SAFETY: the context was allocated by this function and is not reachable
    // by libavformat yet. The interrupt closure outlives the context because
    // its guard is transferred below.
    unsafe {
        (*context).interrupt_callback = interrupt.interrupt;
        (*context).flags |= flags;
    }

    let url = CString::new(config.stream.url.as_str())
        .map_err(|_| RecorderError::Open(FfmpegError::InvalidData))?;

    let mut raw_options = unsafe { options.disown() };
    let result = unsafe {
        sys::avformat_open_input(
            &mut context,
            url.as_ptr(),
            ptr::null_mut(),
            &mut raw_options,
        )
    };
    let _ = unsafe { Dictionary::own(raw_options) };

    if result < 0 {
        unsafe { sys::avformat_close_input(&mut context) };
        return Err(RecorderError::Open(FfmpegError::from(result)));
    }

    let result = unsafe { sys::avformat_find_stream_info(context, ptr::null_mut()) };
    if result < 0 {
        unsafe { sys::avformat_close_input(&mut context) };
        return Err(RecorderError::Open(FfmpegError::from(result)));
    }

    // SAFETY: the context is fully initialised and exclusively owned now.
    Ok(unsafe { Input::wrap_with_interrupt(context, interrupt.guard) })
}

/// Allocates an HLS output context.
///
/// The HLS muxer sets `AVFMT_NOFILE` and opens the playlist and segment files
/// itself, so no `AVIOContext` is created here.
fn open_output(config: &Config) -> RecorderResult<Output> {
    let playlist = playlist_filename(config);

    let path = CString::new(playlist.to_string_lossy().as_ref())
        .map_err(|_| RecorderError::Write(FfmpegError::InvalidData))?;
    let format_name =
        CString::new("hls").map_err(|_| RecorderError::Write(FfmpegError::InvalidData))?;

    let mut context = ptr::null_mut();
    let result = unsafe {
        sys::avformat_alloc_output_context2(
            &mut context,
            ptr::null_mut(),
            format_name.as_ptr(),
            path.as_ptr(),
        )
    };

    if result < 0 || context.is_null() {
        if !context.is_null() {
            unsafe { sys::avformat_free_context(context) };
        }

        let error = if result < 0 {
            FfmpegError::from(result)
        } else {
            FfmpegError::Unknown
        };
        return Err(RecorderError::Write(error));
    }

    // SAFETY: the context was allocated by this function.
    Ok(unsafe { Output::wrap(context) })
}

fn add_streams(
    output: &mut Output,
    selected: &[SelectedStream],
) -> RecorderResult<HashMap<usize, usize>> {
    let mut stream_map = HashMap::with_capacity(selected.len());

    for (output_index, stream) in selected.iter().enumerate() {
        let context = codec::Context::from_parameters(stream.parameters.clone())
            .map_err(RecorderError::Write)?;

        let mut output_stream = output
            .add_stream_with(&context)
            .map_err(RecorderError::Write)?;

        output_stream.set_time_base(stream.time_base);

        stream_map.extend([(stream.source_index, output_index)]);
    }

    Ok(stream_map)
}

fn write_header(output: &mut Output, config: &Config) -> RecorderResult<()> {
    let segment_filename = config
        .video_directory
        .join(satori_common::SEGMENT_FILENAME_FORMAT);

    let mut options = Dictionary::new();
    options.set("hls_time", &config.stream.hls_segment_time.to_string());
    options.set(
        "hls_list_size",
        &config.stream.hls_retained_segment_count.to_string(),
    );
    options.set("hls_flags", "append_list+delete_segments");
    options.set("hls_segment_filename", &segment_filename.to_string_lossy());
    options.set("strftime", "1");
    if let Some(avoid_negative_ts) = config.stream.avoid_negative_ts {
        options.set("avoid_negative_ts", avoid_negative_ts.as_str());
    }

    let _ = output
        .write_header_with(options)
        .map_err(RecorderError::Write)?;

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn capture(
    input: &mut Input,
    output: &mut Output,
    stream_map: &HashMap<usize, usize>,
    timestamp_fixers: &mut HashMap<usize, TimestampFixer>,
    video_source_index: usize,
    snapshot_tx: &SyncSender<Packet>,
    cancel: &AtomicBool,
    stall: &AtomicBool,
    health: &Health,
) -> RecorderResult<()> {
    let mut packet = Packet::empty();
    let mut skip_until_keyframe = false;
    let mut snapshots_active = true;

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(RecorderError::Interrupted);
        }

        match packet.read(input) {
            Ok(()) => {}
            Err(FfmpegError::Eof) => return Ok(()),
            Err(FfmpegError::InvalidData) => continue,
            Err(error) => return Err(classify_read_error(&error, cancel, stall)),
        }

        health.note_data(SystemTime::now());

        metrics::counter!(o11y::METRIC_INPUT_PACKETS_TOTAL).increment(1);
        metrics::counter!(o11y::METRIC_INPUT_BYTES_TOTAL).increment(packet.size() as u64);

        let source_index = packet.stream();
        let Some(output_index) = stream_map.get(&source_index).copied() else {
            continue;
        };

        let is_video = source_index == video_source_index;
        let is_keyframe = packet.flags().contains(PacketFlags::KEY);

        let mut forward = is_video && snapshots_active;
        if forward && skip_until_keyframe {
            forward = is_keyframe;
            skip_until_keyframe = !forward;
        }

        if let Some(fixer) = timestamp_fixers.get_mut(&source_index) {
            fixer.fix(&mut packet);
        }

        // The muxer takes ownership of the packet it is given, so the decoder
        // needs its own reference before the packet is written.
        let decoded = forward.then(|| packet.clone());

        packet.set_stream(output_index);

        if let Err(error) = packet.write_interleaved(output) {
            metrics::counter!(o11y::METRIC_SEGMENT_WRITE_ERRORS_TOTAL).increment(1);
            return Err(RecorderError::Write(error));
        }

        if let Some(decoded) = decoded {
            match snapshot_tx.try_send(decoded) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    skip_until_keyframe = true;
                    metrics::counter!(o11y::METRIC_JPEG_FRAMES_DROPPED_TOTAL).increment(1);
                }
                Err(TrySendError::Disconnected(_)) => {
                    snapshots_active = false;
                }
            }
        }
    }
}

fn classify_read_error(
    error: &FfmpegError,
    cancel: &AtomicBool,
    stall: &AtomicBool,
) -> RecorderError {
    if cancel.load(Ordering::Relaxed) {
        RecorderError::Interrupted
    } else if stall.load(Ordering::Relaxed) {
        RecorderError::Stalled
    } else {
        RecorderError::Read(*error)
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn packet(pts: Option<i64>, dts: Option<i64>, duration: i64) -> Packet {
        let mut packet = Packet::empty();
        packet.set_pts(pts);
        packet.set_dts(dts);
        packet.set_duration(duration);
        packet
    }

    #[test]
    fn fills_missing_timestamps() {
        let mut fixer = TimestampFixer::new(9000);
        let mut first = packet(None, None, 0);
        fixer.fix(&mut first);

        assert_eq!((first.pts(), first.dts()), (Some(0), Some(0)));

        let mut second = packet(None, None, 0);
        fixer.fix(&mut second);

        assert_eq!((second.pts(), second.dts()), (Some(9000), Some(9000)));
    }

    #[test]
    fn bumps_duplicate_dts() {
        let mut fixer = TimestampFixer::new(9000);
        let mut first = packet(None, None, 0);
        fixer.fix(&mut first);

        let mut second = packet(Some(0), Some(0), 0);
        fixer.fix(&mut second);

        assert_eq!((second.pts(), second.dts()), (Some(1), Some(1)));
    }

    #[test]
    fn preserves_valid_timestamps() {
        let mut fixer = TimestampFixer::new(9000);
        let mut first = packet(Some(0), Some(0), 0);
        fixer.fix(&mut first);

        let mut second = packet(Some(9000), Some(9000), 0);
        fixer.fix(&mut second);

        assert_eq!((second.pts(), second.dts()), (Some(9000), Some(9000)));
    }

    #[test]
    fn estimates_default_duration_from_frame_rate() {
        assert_eq!(
            default_duration_ticks(Rational::new(1, 90000), Rational::new(10, 1)),
            9000
        );
        assert_eq!(
            default_duration_ticks(Rational::new(1, 90000), Rational::new(0, 0)),
            1
        );
    }
}
