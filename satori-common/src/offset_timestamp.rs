use jiff::{SignedDuration, Timestamp, ZonedDateTime, fmt::temporal::Pieces, tz};
use serde::de;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::cmp::Ordering;
use std::fmt;
use std::ops::{Add, AddAssign, Sub};
use std::str::FromStr;

/// An instant in time paired with a fixed UTC offset.
///
/// Unlike [`Timestamp`], the offset is retained when parsing, serializing
/// and formatting. [`fmt::Display`] always writes an explicit numeric offset
/// (e.g. `+00:00`, never `Z`), whereas [`Serialize`] normalizes a zero offset
/// to `Z` and writes non-zero offsets explicitly. This matters because event
/// object keys are derived from the event metadata timestamp (see
/// [`crate::EventMetadata::filename`]), and event timestamps in stored JSON
/// may carry a non-zero offset.
///
/// Ordering and equality are based on the instant alone, so values with
/// different offsets that represent the same moment compare as equal.
#[derive(Debug, Clone, Copy)]
pub struct OffsetTimestamp {
    timestamp: Timestamp,
    offset: tz::Offset,
}

impl OffsetTimestamp {
    /// The current time with a zero (UTC) offset.
    pub fn now() -> Self {
        Self::new(Timestamp::now(), tz::Offset::UTC)
    }

    /// Creates a value from an instant and a fixed UTC offset.
    pub fn new(timestamp: Timestamp, offset: tz::Offset) -> Self {
        Self { timestamp, offset }
    }

    /// The underlying instant.
    pub fn timestamp(&self) -> Timestamp {
        self.timestamp
    }

    /// The fixed UTC offset.
    pub fn offset(&self) -> tz::Offset {
        self.offset
    }

    /// Parses a datetime using a strftime-style `format`.
    ///
    /// The format must yield a UTC offset (for example `%z` or `%:z`),
    /// which is retained on the result.
    ///
    /// # Errors
    ///
    /// Returns an error if the format is invalid, the input does not
    /// match the format, or a UTC offset could not be determined.
    pub fn strptime(
        format: impl AsRef<[u8]>,
        input: impl AsRef<[u8]>,
    ) -> Result<Self, jiff::Error> {
        Ok(Self::from_zoned_datetime(&ZonedDateTime::strptime(
            format, input,
        )?))
    }

    fn from_zoned_datetime(zdt: &ZonedDateTime) -> Self {
        Self {
            timestamp: zdt.timestamp(),
            offset: zdt.offset(),
        }
    }
}

impl FromStr for OffsetTimestamp {
    type Err = jiff::Error;

    /// Parses an RFC 3339 datetime, retaining any UTC offset.
    ///
    /// # Errors
    ///
    /// Returns an error if the input is not a valid RFC 3339 datetime
    /// with a UTC offset.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        // Parse the instant first: this validates the input and rejects
        // datetimes that lack a UTC offset.
        let timestamp = Timestamp::from_str(s)?;
        // `Timestamp` does not retain the offset, so recover it from the
        // parsed pieces. The offset is guaranteed to be present here,
        // because instant parsing above would have failed otherwise.
        let offset = Pieces::parse(s)?
            .to_numeric_offset()
            .expect("UTC offset presence is validated by instant parsing");
        Ok(Self { timestamp, offset })
    }
}

impl fmt::Display for OffsetTimestamp {
    /// Formats as RFC 3339 with an explicit UTC offset (never `Z`).
    ///
    /// The formatter precision controls fractional second digits: unset
    /// uses the minimum precision required to be lossless, and a
    /// precision of `0` truncates the fractional component.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let displayed = self.timestamp.display_with_offset(self.offset);
        match f.precision() {
            Some(precision) => write!(f, "{:.1$}", displayed, precision),
            None => write!(f, "{displayed}"),
        }
    }
}

impl Serialize for OffsetTimestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.offset.is_zero() {
            // Retain the historical wire format: zero offsets are written as `Z`.
            serializer.serialize_str(&self.timestamp.to_string())
        } else {
            serializer.serialize_str(&self.to_string())
        }
    }
}

impl<'de> Deserialize<'de> for OffsetTimestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OffsetTimestampVisitor;

        impl<'de> de::Visitor<'de> for OffsetTimestampVisitor {
            type Value = OffsetTimestamp;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("an RFC 3339 formatted date and time string")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<OffsetTimestamp, E> {
                value.parse().map_err(de::Error::custom)
            }
        }

        deserializer.deserialize_str(OffsetTimestampVisitor)
    }
}

impl Add<SignedDuration> for OffsetTimestamp {
    type Output = OffsetTimestamp;

    fn add(self, rhs: SignedDuration) -> OffsetTimestamp {
        Self::new(self.timestamp + rhs, self.offset)
    }
}

impl Sub<SignedDuration> for OffsetTimestamp {
    type Output = OffsetTimestamp;

    fn sub(self, rhs: SignedDuration) -> OffsetTimestamp {
        Self::new(self.timestamp - rhs, self.offset)
    }
}

impl AddAssign<SignedDuration> for OffsetTimestamp {
    fn add_assign(&mut self, rhs: SignedDuration) {
        self.timestamp += rhs;
    }
}

impl Sub<OffsetTimestamp> for OffsetTimestamp {
    type Output = SignedDuration;

    fn sub(self, rhs: OffsetTimestamp) -> SignedDuration {
        self.timestamp - rhs.timestamp
    }
}

impl PartialEq for OffsetTimestamp {
    fn eq(&self, rhs: &OffsetTimestamp) -> bool {
        self.timestamp == rhs.timestamp
    }
}

impl Eq for OffsetTimestamp {}

impl PartialOrd for OffsetTimestamp {
    fn partial_cmp(&self, rhs: &OffsetTimestamp) -> Option<Ordering> {
        Some(self.cmp(rhs))
    }
}

impl Ord for OffsetTimestamp {
    fn cmp(&self, rhs: &OffsetTimestamp) -> Ordering {
        self.timestamp.cmp(&rhs.timestamp)
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Wrapper {
        value: OffsetTimestamp,
    }

    #[test]
    fn parse_rfc3339_with_offset() {
        let value: OffsetTimestamp = "2022-11-20T05:28:30+05:00".parse().unwrap();
        assert_eq!(value.to_string(), "2022-11-20T05:28:30+05:00");
        assert!(!value.offset().is_zero());
    }

    #[test]
    fn parse_rfc3339_zulu() {
        let value: OffsetTimestamp = "2022-11-20T05:28:30Z".parse().unwrap();
        assert!(value.offset().is_zero());
        // Display never emits `Z`, even for a zero offset.
        assert_eq!(value.to_string(), "2022-11-20T05:28:30+00:00");
    }

    #[test]
    fn parse_fractional_seconds() {
        let value: OffsetTimestamp = "2022-11-20T05:28:30.123456789+05:00".parse().unwrap();
        assert_eq!(value.to_string(), "2022-11-20T05:28:30.123456789+05:00");
        assert_eq!(
            format!("{value:.0}"),
            "2022-11-20T05:28:30+05:00",
            "precision 0 truncates the fractional component"
        );
    }

    #[test]
    fn equality_and_ordering_use_instant() {
        let east = "2022-11-20T05:28:30+05:00"
            .parse::<OffsetTimestamp>()
            .unwrap();
        let zulu = "2022-11-20T00:28:30Z".parse::<OffsetTimestamp>().unwrap();
        let later = "2022-11-20T00:39:00Z".parse::<OffsetTimestamp>().unwrap();

        assert_eq!(east, zulu);
        assert!(east < later);
        assert!(later > east);
    }

    #[test]
    fn arithmetic_retains_offset() {
        let value: OffsetTimestamp = "2022-11-20T05:28:30+05:00".parse().unwrap();

        let later = value + SignedDuration::from_secs(90);
        assert_eq!(later.to_string(), "2022-11-20T05:30:00+05:00");

        let earlier = value - SignedDuration::from_mins(30);
        assert_eq!(earlier.to_string(), "2022-11-20T04:58:30+05:00");

        let mut incrementing = value;
        incrementing += SignedDuration::from_secs(1);
        assert_eq!(incrementing.to_string(), "2022-11-20T05:28:31+05:00");

        assert_eq!(later - value, SignedDuration::from_secs(90));
    }

    #[test]
    fn strptime_retains_offset() {
        let value =
            OffsetTimestamp::strptime("%Y-%m-%dT%H_%M_%S%z", "2022-12-30T18_10_00+0000").unwrap();
        assert_eq!(value.to_string(), "2022-12-30T18:10:00+00:00");

        let value =
            OffsetTimestamp::strptime("%Y-%m-%dT%H_%M_%S%z", "2022-12-30T18_10_00+0530").unwrap();
        assert_eq!(value.to_string(), "2022-12-30T18:10:00+05:30");
    }

    #[test]
    fn serde_round_trip_with_offset() {
        let json = r#"{"value":"2022-11-20T05:28:30+05:00"}"#;
        let wrapper: Wrapper = serde_json::from_str(json).unwrap();
        assert_eq!(
            wrapper.value.offset(),
            "2022-11-20T05:28:30+05:00"
                .parse::<OffsetTimestamp>()
                .unwrap()
                .offset()
        );
        assert_eq!(serde_json::to_string(&wrapper).unwrap(), json);
    }

    #[test]
    fn serde_zero_offset_uses_zulu() {
        let json = r#"{"value":"2022-11-20T05:28:30Z"}"#;
        let wrapper: Wrapper = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&wrapper).unwrap(), json);

        // An explicit zero offset is normalized to `Z` on serialization.
        let wrapper: Wrapper =
            serde_json::from_str(r#"{"value":"2022-11-20T05:28:30+00:00"}"#).unwrap();
        assert_eq!(serde_json::to_string(&wrapper).unwrap(), json);
    }

    #[test]
    fn serde_round_trip_fractional_seconds() {
        let json = r#"{"value":"2022-11-20T05:28:30.123456789+05:00"}"#;
        let wrapper: Wrapper = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&wrapper).unwrap(), json);
    }
}
