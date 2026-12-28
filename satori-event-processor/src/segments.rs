use jiff::SignedDuration;
use satori_common::OffsetTimestamp;

pub(crate) struct Playlist {
    pub(crate) segments: Vec<SegmentFile>,
}

impl Playlist {
    pub(crate) fn between(
        &self,
        start: OffsetTimestamp,
        end: OffsetTimestamp,
    ) -> Vec<&SegmentFile> {
        self.segments
            .iter()
            .filter(|s| s.between(start, end))
            .collect()
    }
}

impl From<m3u8_rs::MediaPlaylist> for Playlist {
    fn from(playlist: m3u8_rs::MediaPlaylist) -> Self {
        Self {
            segments: playlist.segments.into_iter().map(|i| i.into()).collect(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct SegmentFile {
    pub(crate) filename: String,

    start: OffsetTimestamp,
    end: OffsetTimestamp,
}

impl SegmentFile {
    pub(crate) fn between(&self, start: OffsetTimestamp, end: OffsetTimestamp) -> bool {
        !((start < self.start && end < self.start) || self.end < start && self.end < end)
    }
}

impl From<m3u8_rs::MediaSegment> for SegmentFile {
    fn from(segment: m3u8_rs::MediaSegment) -> Self {
        let start = OffsetTimestamp::strptime(satori_common::SEGMENT_FILENAME_FORMAT, &segment.uri)
            .unwrap();

        let end = start + SignedDuration::try_from_secs_f32(segment.duration).unwrap();

        Self {
            filename: segment.uri,
            start,
            end,
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn get_test_file() -> SegmentFile {
        SegmentFile {
            filename: Default::default(),
            start: "2022-12-30T18:10:00Z".parse().unwrap(),
            end: "2022-12-30T18:11:00Z".parse().unwrap(),
        }
    }

    #[test]
    fn test_segment_file_between_1() {
        let file = get_test_file();
        assert!(file.between(
            "2022-12-30T18:09:30Z".parse().unwrap(),
            "2022-12-30T18:10:30Z".parse().unwrap(),
        ));
    }

    #[test]
    fn test_segment_file_between_2() {
        let file = get_test_file();
        assert!(file.between(
            "2022-12-30T18:10:30Z".parse().unwrap(),
            "2022-12-30T18:11:30Z".parse().unwrap(),
        ));
    }

    #[test]
    fn test_segment_file_between_not_1() {
        let file = get_test_file();
        assert!(!file.between(
            "2022-12-30T18:12:00Z".parse().unwrap(),
            "2022-12-30T18:13:00Z".parse().unwrap(),
        ));
    }

    #[test]
    fn test_segment_file_between_not_2() {
        let file = get_test_file();
        assert!(!file.between(
            "2022-12-30T18:08:00Z".parse().unwrap(),
            "2022-12-30T18:09:00Z".parse().unwrap(),
        ));
    }
}
