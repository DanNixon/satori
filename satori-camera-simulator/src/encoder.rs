use crate::cli::{Resolution, VideoEncoding};
use bytes::Bytes;
use ffmpeg_next::{
    Dictionary, Error, Rational,
    codec::{
        self,
        encoder::video as video_encoder,
        packet::{Flags, Packet},
    },
    error::EAGAIN,
    format::Pixel,
    frame,
};
use std::sync::Arc;
use xiu_core::{
    media::{
        FramePayload, MediaFrame, Rational as MediaRational, SharedFrame, VideoCodec,
        VideoCodecConfig,
    },
    ring::GopRingBuffer,
};

/// Errors returned while initializing or driving the video encoder.
#[derive(Debug, thiserror::Error)]
pub enum EncoderError {
    #[error("no {0} encoder available in this FFmpeg build")]
    CodecNotFound(&'static str),
    #[error(transparent)]
    Ffmpeg(#[from] Error),
}

/// Encodes rendered `YUV420p` frames with `libx264`/`libx265` and converts
/// the resulting Annex-B packets into [`MediaFrame`]s for the streaming hub.
///
/// Encoded parameter sets (SPS/PPS or VPS/SPS/PPS) are published to the
/// stream's [`GopRingBuffer`] so attached players can configure their
/// decoders without out-of-band signaling.
pub struct VideoEncoder {
    encoder: video_encoder::Encoder,
    frame: frame::Video,
    width: u32,
    height: u32,
    next_pts: i64,
    video_codec: VideoCodec,
    time_base: MediaRational,
    ring: Arc<GopRingBuffer>,
    packet: Packet,
}

impl VideoEncoder {
    /// Opens a low-latency `libx264`/`libx265` encoder for `YUV420p` frames.
    ///
    /// # Errors
    ///
    /// Returns an error if FFmpeg has no matching encoder or the encoder
    /// cannot be opened with the low-latency options.
    pub fn new(
        encoding: VideoEncoding,
        resolution: Resolution,
        fps: u32,
        ring: Arc<GopRingBuffer>,
    ) -> Result<Self, EncoderError> {
        let (encoder_name, codec_name, video_codec) = match encoding {
            VideoEncoding::H264 => ("libx264", "H.264", VideoCodec::H264),
            VideoEncoding::H265 => ("libx265", "H.265", VideoCodec::H265),
        };
        let codec = codec::encoder::find_by_name(encoder_name)
            .ok_or(EncoderError::CodecNotFound(codec_name))?;

        let mut context = codec::Context::new_with_codec(codec);
        context.set_time_base(Rational::new(1, fps as i32));
        context.set_frame_rate(Some(Rational::new(fps as i32, 1)));
        // Closed GOPs keep every keyframe an IDR, which both encoders repeat
        // parameter sets for and which all players can decode from.
        context.set_flags(codec::Flags::CLOSED_GOP);

        let mut video = context.encoder().video()?;
        video.set_width(resolution.width);
        video.set_height(resolution.height);
        video.set_format(Pixel::YUV420P);
        video.set_gop(fps);

        let mut options = Dictionary::new();
        options.set("preset", "ultrafast");
        options.set("tune", "zerolatency");
        match encoding {
            VideoEncoding::H264 => {
                // Repeat SPS/PPS in every keyframe so late-joining clients
                // can decode without out-of-band parameter sets.
                options.set("x264opts", "repeat-headers=1");
            }
            VideoEncoding::H265 => {
                options.set("x265-params", "repeat-headers=1");
            }
        }
        let encoder = video.open_with(options)?;

        let frame = frame::Video::new(Pixel::YUV420P, resolution.width, resolution.height);
        Ok(Self {
            encoder,
            frame,
            width: resolution.width,
            height: resolution.height,
            next_pts: 0,
            video_codec,
            time_base: MediaRational::new(1, fps).expect("fps is never zero"),
            ring,
            packet: Packet::empty(),
        })
    }

    /// Copies the rendered `YUV420p` planes into the reusable encoder frame
    /// (respecting plane strides) and encodes it, returning all packets the
    /// encoder released, ready to be pushed to the hub.
    ///
    /// # Errors
    ///
    /// Returns an error if the frame cannot be sent to or received from the
    /// encoder.
    pub fn encode_frame(
        &mut self,
        y: &[u8],
        u: &[u8],
        v: &[u8],
    ) -> Result<Vec<SharedFrame>, EncoderError> {
        self.copy_planes(y, u, v);
        self.frame.set_pts(Some(self.next_pts));
        self.next_pts += 1;
        self.encoder.send_frame(&self.frame)?;
        self.drain_packets()
    }

    /// Signals end of stream and drains any remaining buffered packets.
    ///
    /// # Errors
    ///
    /// Returns an error if the encoder rejects the flush or fails while
    /// draining.
    pub fn flush(&mut self) -> Result<Vec<SharedFrame>, EncoderError> {
        self.encoder.send_eof()?;
        self.drain_packets()
    }

    /// Receives encoded packets until the encoder reports it needs more
    /// input (or the stream is exhausted after a flush), converting each
    /// into a [`MediaFrame`].
    fn drain_packets(&mut self) -> Result<Vec<SharedFrame>, EncoderError> {
        let mut frames = Vec::new();
        loop {
            match self.encoder.receive_packet(&mut self.packet) {
                Ok(()) => {
                    if let Some(frame) = self.process_packet(&self.packet) {
                        frames.push(frame);
                    }
                }
                // `EAGAIN` means the encoder needs more input; `Eof` means
                // the encoder is fully drained after `send_eof`.
                Err(e) if e == Error::Other { errno: EAGAIN } || e == Error::Eof => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(frames)
    }

    /// Copies packed planes into the encoder frame, honouring the strides
    /// FFmpeg allocated for each plane.
    fn copy_planes(&mut self, y: &[u8], u: &[u8], v: &[u8]) {
        let chroma_width = (self.width / 2) as usize;
        let chroma_height = (self.height / 2) as usize;
        copy_plane(
            self.frame.data_mut(0),
            y,
            self.width as usize,
            self.height as usize,
        );
        copy_plane(self.frame.data_mut(1), u, chroma_width, chroma_height);
        copy_plane(self.frame.data_mut(2), v, chroma_width, chroma_height);
    }

    /// Converts one encoded Annex-B packet into a [`MediaFrame`], publishing
    /// any newly seen codec parameter sets to the stream ring.
    fn process_packet(&self, packet: &Packet) -> Option<SharedFrame> {
        let data = packet.data()?;
        let data = Bytes::copy_from_slice(data);
        let units: Vec<Bytes> = xiu_codec::nalu::split_annexb_nalus(&data)
            .into_iter()
            .collect();
        if units.is_empty() {
            return None;
        }

        if let Some(config) = self.extract_video_config(&units) {
            self.ring.set_video_config(config);
        }

        let pts = packet.pts().unwrap_or(self.next_pts - 1);
        let dts = packet.dts().unwrap_or(pts);
        let frame = MediaFrame {
            dts_us: MediaRational::rescale(dts, self.time_base, MediaRational::US).max(0),
            pts_us: MediaRational::rescale(pts, self.time_base, MediaRational::US).max(0),
            payload: FramePayload::Video {
                codec: self.video_codec,
                is_keyframe: packet.flags().contains(Flags::KEY),
                units: Arc::from(units.as_slice()),
                total_bytes: units.iter().map(Bytes::len).sum(),
            },
        };
        Some(Arc::new(frame))
    }

    /// Extracts H.264 SPS/PPS or H.265 VPS/SPS/PPS from a packet's NAL units
    /// and builds the matching [`VideoCodecConfig`].
    fn extract_video_config(&self, units: &[Bytes]) -> Option<VideoCodecConfig> {
        match self.video_codec {
            VideoCodec::H264 => {
                let mut sps = None;
                let mut pps = None;
                for unit in units {
                    if unit.is_empty() {
                        continue;
                    }
                    match unit[0] & 0x1F {
                        7 => sps = Some(unit.clone()),
                        8 => pps = Some(unit.clone()),
                        _ => {}
                    }
                }
                let (sps, pps) = (sps?, pps?);
                let (width, height) = xiu_codec::h264::parse_sps_dimensions(&sps);
                Some(VideoCodecConfig::H264 {
                    sps,
                    pps,
                    width: Self::or_configured(width, self.width),
                    height: Self::or_configured(height, self.height),
                })
            }
            VideoCodec::H265 => {
                let mut vps = None;
                let mut sps = None;
                let mut pps = None;
                for unit in units {
                    if unit.len() < 2 {
                        continue;
                    }
                    match (unit[0] >> 1) & 0x3F {
                        32 => vps = Some(unit.clone()),
                        33 => sps = Some(unit.clone()),
                        34 => pps = Some(unit.clone()),
                        _ => {}
                    }
                }
                let (vps, sps, pps) = (vps?, sps?, pps?);
                let (width, height) = xiu_codec::h265::parse_hevc_sps_dimensions(&sps);
                Some(VideoCodecConfig::H265 {
                    vps,
                    sps,
                    pps,
                    width: Self::or_configured(width, self.width),
                    height: Self::or_configured(height, self.height),
                })
            }
            VideoCodec::Av1 => None,
        }
    }

    fn or_configured(parsed: u32, configured: u32) -> u32 {
        if parsed > 0 { parsed } else { configured }
    }
}

/// Copies one packed plane row-by-row into the encoder frame plane, which may
/// have a larger stride than the source width.
fn copy_plane(dst: &mut [u8], src: &[u8], width: usize, height: usize) {
    assert!(dst.len() >= width * height, "destination plane too small");
    let stride = dst.len() / height;
    for row in 0..height {
        dst[row * stride..row * stride + width]
            .copy_from_slice(&src[row * width..row * width + width]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn silence_ffmpeg_logs() {
        ffmpeg_next::log::set_level(ffmpeg_next::log::Level::Error);
    }

    fn small_resolution() -> Resolution {
        Resolution::new(128, 128).unwrap()
    }

    fn new_ring() -> Arc<GopRingBuffer> {
        GopRingBuffer::new(8)
    }

    fn blank_planes(resolution: Resolution) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let (w, h) = (resolution.width as usize, resolution.height as usize);
        (vec![16; w * h], vec![128; w * h / 4], vec![128; w * h / 4])
    }

    fn video_units(frame: &MediaFrame) -> &[Bytes] {
        match &frame.payload {
            FramePayload::Video { units, .. } => units,
            _ => panic!("expected a video frame"),
        }
    }

    #[test]
    fn h264_encoder_produces_keyframe_with_parameter_sets() {
        silence_ffmpeg_logs();
        let ring = new_ring();
        let mut encoder = VideoEncoder::new(
            VideoEncoding::H264,
            small_resolution(),
            15,
            Arc::clone(&ring),
        )
        .expect("libx264 encoder available");
        let (y, u, v) = blank_planes(small_resolution());

        let frames = encoder.encode_frame(&y, &u, &v).unwrap();
        assert!(!frames.is_empty(), "first frame must encode immediately");

        let frame = &frames[0];
        assert!(frame.is_video_keyframe(), "first frame must be a keyframe");
        assert_eq!(frame.pts_us, 0);
        assert!(!video_units(frame).is_empty());

        let config = ring.tracks.load().video.clone();
        let Some(VideoCodecConfig::H264 {
            sps,
            pps,
            width,
            height,
        }) = config.as_deref()
        else {
            panic!("expected H.264 codec config on the ring");
        };
        assert!(!sps.is_empty());
        assert!(!pps.is_empty());
        assert_eq!((*width, *height), (128, 128));
    }

    #[test]
    fn h265_encoder_produces_keyframe_with_parameter_sets() {
        silence_ffmpeg_logs();
        let ring = new_ring();
        let mut encoder = VideoEncoder::new(
            VideoEncoding::H265,
            small_resolution(),
            15,
            Arc::clone(&ring),
        )
        .expect("libx265 encoder available");
        let (y, u, v) = blank_planes(small_resolution());

        let frames = encoder.encode_frame(&y, &u, &v).unwrap();
        assert!(!frames.is_empty(), "first frame must encode immediately");
        assert!(frames[0].is_video_keyframe());

        let config = ring.tracks.load().video.clone();
        let Some(VideoCodecConfig::H265 {
            vps,
            sps,
            pps,
            width,
            height,
        }) = config.as_deref()
        else {
            panic!("expected H.265 codec config on the ring");
        };
        assert!(!vps.is_empty());
        assert!(!sps.is_empty());
        assert!(!pps.is_empty());
        assert_eq!((*width, *height), (128, 128));
    }

    #[test]
    fn keyframes_recur_at_gop_size() {
        silence_ffmpeg_logs();
        let ring = new_ring();
        let fps = 15;
        let mut encoder =
            VideoEncoder::new(VideoEncoding::H264, small_resolution(), fps, ring).unwrap();
        let (y, u, v) = blank_planes(small_resolution());

        let mut keyframe_pts = Vec::new();
        for _ in 0..(fps as i64 * 3) {
            let frames = encoder.encode_frame(&y, &u, &v).unwrap();
            keyframe_pts.extend(
                frames
                    .iter()
                    .filter(|frame| frame.is_video_keyframe())
                    .map(|frame| frame.pts_us),
            );
        }
        assert!(!keyframe_pts.is_empty());
        assert_eq!(keyframe_pts[0], 0, "stream must start with a keyframe");
        if keyframe_pts.len() >= 2 {
            assert!(
                keyframe_pts[1] >= 1_000_000,
                "second keyframe must not arrive before one GOP (1s)"
            );
        }
    }

    #[test]
    fn pts_advances_with_frame_rate() {
        silence_ffmpeg_logs();
        let ring = new_ring();
        let fps = 10;
        let mut encoder =
            VideoEncoder::new(VideoEncoding::H264, small_resolution(), fps, ring).unwrap();
        let (y, u, v) = blank_planes(small_resolution());

        let mut last_pts = None;
        for _ in 0..5 {
            let frames = encoder.encode_frame(&y, &u, &v).unwrap();
            for frame in &frames {
                last_pts = Some(frame.pts_us);
            }
        }
        assert_eq!(last_pts, Some(4 * 1_000_000 / fps as i64));
    }

    #[test]
    fn flush_drains_without_error() {
        silence_ffmpeg_logs();
        let ring = new_ring();
        let mut encoder =
            VideoEncoder::new(VideoEncoding::H264, small_resolution(), 15, ring).unwrap();
        let (y, u, v) = blank_planes(small_resolution());
        assert!(encoder.encode_frame(&y, &u, &v).is_ok());
        assert!(encoder.flush().is_ok());
    }
}
