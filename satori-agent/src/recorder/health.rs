use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Liveness of the recording pipeline as reported by the health endpoint.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StreamState {
    /// Not connected to the camera.
    Disconnected,
    /// Receiving media normally.
    Connected,
    /// Connected, but no media has been received within the stall timeout.
    Stalled,
}

impl StreamState {
    pub(crate) fn is_healthy(self) -> bool {
        matches!(self, StreamState::Connected)
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            StreamState::Disconnected => "disconnected",
            StreamState::Connected => "connected",
            StreamState::Stalled => "stalled",
        }
    }
}

/// Lock-free, shared view of recorder liveness.
///
/// Written by the capture thread and read by the health endpoint and the
/// metrics refresh task.
#[derive(Default)]
pub(crate) struct Health {
    connected: AtomicBool,
    last_data_millis: AtomicU64,
}

fn to_millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

fn from_millis(millis: u64) -> Option<SystemTime> {
    if millis == 0 {
        None
    } else {
        Some(UNIX_EPOCH + Duration::from_millis(millis))
    }
}

impl Health {
    /// Marks the start of a capture attempt.
    pub(crate) fn begin_attempt(&self) {
        self.connected.store(false, Ordering::Relaxed);
    }

    /// Marks the input as open and ready to receive media.
    pub(crate) fn mark_connected(&self, now: SystemTime) {
        self.last_data_millis
            .store(to_millis(now), Ordering::Relaxed);
        self.connected.store(true, Ordering::Relaxed);
    }

    pub(crate) fn mark_disconnected(&self) {
        self.connected.store(false, Ordering::Relaxed);
    }

    pub(crate) fn note_data(&self, now: SystemTime) {
        self.last_data_millis
            .store(to_millis(now), Ordering::Relaxed);
    }

    pub(crate) fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    /// When media was last received, if ever.
    pub(crate) fn last_data(&self) -> Option<SystemTime> {
        from_millis(self.last_data_millis.load(Ordering::Relaxed))
    }

    /// Whether the input has been connected but silent for longer than
    /// `stall_timeout`.
    ///
    /// Opening the input is deliberately not subject to the watchdog,
    /// because cameras can take a long time to answer and cutting off a
    /// slow connection would prevent it from ever succeeding.
    pub(crate) fn is_stalled(&self, stall_timeout: Duration, now: SystemTime) -> bool {
        if !self.is_connected() {
            return false;
        }

        let last_data = match from_millis(self.last_data_millis.load(Ordering::Relaxed)) {
            Some(last_data) => last_data,
            None => return false,
        };

        now.duration_since(last_data).unwrap_or_default() > stall_timeout
    }

    pub(crate) fn state(&self, stall_timeout: Duration, now: SystemTime) -> StreamState {
        if !self.is_connected() {
            StreamState::Disconnected
        } else if self.is_stalled(stall_timeout, now) {
            StreamState::Stalled
        } else {
            StreamState::Connected
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    }

    #[test]
    fn disconnected_until_connected() {
        let health = Health::default();
        let now = now();

        assert_eq!(
            health.state(Duration::from_secs(30), now),
            StreamState::Disconnected
        );

        health.begin_attempt();
        assert_eq!(
            health.state(Duration::from_secs(30), now),
            StreamState::Disconnected
        );

        health.mark_connected(now);
        assert_eq!(
            health.state(Duration::from_secs(30), now),
            StreamState::Connected
        );
    }

    #[test]
    fn stalls_when_data_stops_arriving() {
        let health = Health::default();
        let start = now();
        let stall_timeout = Duration::from_secs(30);

        health.begin_attempt();
        health.mark_connected(start);
        assert!(!health.is_stalled(stall_timeout, start));

        health.note_data(start + Duration::from_secs(10));
        assert!(!health.is_stalled(stall_timeout, start + Duration::from_secs(20)));
        assert!(health.is_stalled(stall_timeout, start + Duration::from_secs(41)));

        assert_eq!(
            health.state(stall_timeout, start + Duration::from_secs(41)),
            StreamState::Stalled
        );
    }

    #[test]
    fn slow_connection_attempts_are_not_stalls() {
        let health = Health::default();
        let start = now();
        let stall_timeout = Duration::from_secs(30);

        health.begin_attempt();

        // A camera can take arbitrarily long to answer, so opening the
        // input is not subject to the stall timeout.
        assert!(
            !health.is_stalled(stall_timeout, start + Duration::from_secs(120)),
            "opening the input should not be subject to the stall timeout"
        );

        health.mark_connected(start + Duration::from_secs(120));
        assert!(
            !health.is_stalled(stall_timeout, start + Duration::from_secs(140)),
            "the stall clock should start when the connection is established"
        );
        assert!(
            health.is_stalled(stall_timeout, start + Duration::from_secs(161)),
            "silence after connecting should stall the input"
        );
    }

    #[test]
    fn stream_state_labels_are_stable() {
        assert_eq!(StreamState::Connected.as_str(), "connected");
        assert_eq!(StreamState::Stalled.as_str(), "stalled");
        assert_eq!(StreamState::Disconnected.as_str(), "disconnected");
        assert!(StreamState::Connected.is_healthy());
        assert!(!StreamState::Stalled.is_healthy());
        assert!(!StreamState::Disconnected.is_healthy());
    }

    #[test]
    fn disconnect_overrides_stall() {
        let health = Health::default();
        let start = now();

        health.begin_attempt();
        health.mark_connected(start);
        health.mark_disconnected();

        assert_eq!(
            health.state(Duration::from_secs(30), start + Duration::from_secs(60)),
            StreamState::Disconnected
        );
    }
}
