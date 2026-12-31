mod error;
mod health;
mod pipeline;
mod snapshot;

pub(crate) use self::health::Health;
pub(crate) use self::pipeline::playlist_filename;

use crate::config::Config;
use crate::o11y;
use crate::recorder::error::RecorderError;
use bytes::Bytes;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::broadcast::Sender;
use tokio::task::JoinHandle;
use tokio::time::{MissedTickBehavior, interval};
use tracing::{debug, error, info, warn};

/// Interval between stall watchdog checks.
const WATCHDOG_INTERVAL: Duration = Duration::from_secs(1);

/// An attempt that ran at least this long resets the reconnect backoff.
const BACKOFF_RESET: Duration = Duration::from_secs(60);

/// How long to wait for a capture attempt to observe cancellation on shutdown.
const STOP_TIMEOUT: Duration = Duration::from_secs(30);

/// Granularity of the cancellation check while waiting to reconnect.
const BACKOFF_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Outcome of a single capture attempt.
enum Attempt {
    /// Cancellation was requested, so no reconnect should happen.
    Stopped,
    /// The input ended cleanly.
    Completed,
    /// The attempt failed.
    Failed(RecorderError),
    /// The capture task panicked.
    Panicked,
}

impl Attempt {
    fn reason(&self) -> &'static str {
        match self {
            Attempt::Stopped => "stopped",
            Attempt::Completed => "eof",
            Attempt::Failed(RecorderError::Stalled) => "stall",
            Attempt::Failed(_) => "error",
            Attempt::Panicked => "panic",
        }
    }
}

/// Supervises the capture pipeline, reconnecting with exponential backoff.
pub(crate) struct Recorder {
    config: Config,
    health: Arc<Health>,
    cancel: Arc<AtomicBool>,
    jpeg_tx: Sender<Bytes>,
    task: Option<JoinHandle<()>>,
}

impl Recorder {
    pub(crate) fn new(config: Config, health: Arc<Health>, jpeg_tx: Sender<Bytes>) -> Self {
        Self {
            config,
            health,
            cancel: Arc::new(AtomicBool::new(false)),
            jpeg_tx,
            task: None,
        }
    }

    pub(crate) async fn start(&mut self) {
        let config = self.config.clone();
        let health = self.health.clone();
        let cancel = self.cancel.clone();
        let jpeg_tx = self.jpeg_tx.clone();
        let handle = tokio::runtime::Handle::current();

        self.task = Some(tokio::spawn(async move {
            supervise(config, health, cancel, jpeg_tx, handle).await;
        }));
    }

    pub(crate) async fn stop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);

        if let Some(task) = self.task.take()
            && tokio::time::timeout(STOP_TIMEOUT, task).await.is_err()
        {
            error!("Capture pipeline did not stop within {STOP_TIMEOUT:?}, abandoning it");
        }
    }
}

async fn supervise(
    config: Config,
    health: Arc<Health>,
    cancel: Arc<AtomicBool>,
    jpeg_tx: Sender<Bytes>,
    handle: tokio::runtime::Handle,
) {
    let mut attempts = 0u32;

    while !cancel.load(Ordering::Relaxed) {
        health.begin_attempt();

        let stalled = Arc::new(AtomicBool::new(false));
        let started = Instant::now();

        let attempt_config = config.clone();
        let attempt_cancel = cancel.clone();
        let attempt_stalled = stalled.clone();
        let attempt_health = health.clone();
        let attempt_jpeg_tx = jpeg_tx.clone();
        let attempt_handle = handle.clone();

        let mut capture = tokio::task::spawn_blocking(move || {
            pipeline::run(
                &attempt_config,
                attempt_cancel,
                attempt_stalled,
                attempt_health,
                attempt_jpeg_tx,
                attempt_handle,
            )
        });

        let mut watchdog = interval(WATCHDOG_INTERVAL);
        watchdog.set_missed_tick_behavior(MissedTickBehavior::Delay);

        let attempt = loop {
            tokio::select! {
                result = &mut capture => {
                    break match result {
                        Ok(Ok(())) => Attempt::Completed,
                        Ok(Err(RecorderError::Interrupted)) => Attempt::Stopped,
                        Ok(Err(error)) => Attempt::Failed(error),
                        Err(join_error) if join_error.is_panic() => {
                            error!("Capture pipeline panicked: {join_error}");
                            Attempt::Panicked
                        }
                        Err(join_error) => {
                            debug!("Capture pipeline stopped: {join_error}");
                            Attempt::Stopped
                        }
                    }
                }
                _ = watchdog.tick() => {
                    if health.is_stalled(config.stall_timeout(), SystemTime::now()) {
                        stalled.store(true, Ordering::Relaxed);
                    }
                }
            }
        };

        let elapsed = started.elapsed();
        health.mark_disconnected();

        let reason = attempt.reason();

        match attempt {
            Attempt::Stopped => break,
            Attempt::Completed => info!("Input ended, reconnecting"),
            Attempt::Failed(RecorderError::Stalled) => {
                warn!(
                    "No stream data within {:?}, reconnecting",
                    config.stall_timeout()
                )
            }
            Attempt::Failed(error) => {
                if let Some(kind) = error.kind() {
                    metrics::counter!(o11y::METRIC_STREAM_ERRORS_TOTAL, "kind" => kind.as_str())
                        .increment(1);
                }

                match error.code() {
                    Some(code) => error!("Capture attempt failed: {error} (code {code})"),
                    None => error!("Capture attempt failed: {error}"),
                }
            }
            Attempt::Panicked => {}
        }

        metrics::counter!(o11y::METRIC_STREAM_RECONNECTS_TOTAL, "reason" => reason).increment(1);

        if cancel.load(Ordering::Relaxed) {
            break;
        }

        if elapsed >= BACKOFF_RESET {
            attempts = 0;
        } else {
            attempts = attempts.saturating_add(1);
        }

        let delay = reconnect_delay(&config, attempts, elapsed);

        debug!("Reconnecting in {delay:?}");

        if !sleep_cancellable(delay, &cancel).await {
            break;
        }
    }

    info!("Recorder stopped");
}

/// The delay before the next reconnect attempt.
///
/// Grows exponentially while failures keep arriving quickly, and resets
/// after an attempt that ran for at least [`BACKOFF_RESET`]. The growth is
/// capped by the configured `max_reconnect_delay`.
fn reconnect_delay(config: &Config, attempts: u32, elapsed: Duration) -> Duration {
    if elapsed >= BACKOFF_RESET {
        return config.reconnect_delay;
    }

    config
        .reconnect_delay
        .saturating_mul(2u32.saturating_pow(attempts.saturating_sub(1)))
        .min(config.max_reconnect_delay())
}

/// Sleeps for `delay`, returning `false` if cancellation was requested.
async fn sleep_cancellable(delay: Duration, cancel: &AtomicBool) -> bool {
    let mut remaining = with_jitter(delay);

    while !cancel.load(Ordering::Relaxed) && !remaining.is_zero() {
        let slice = remaining.min(BACKOFF_POLL_INTERVAL);
        tokio::time::sleep(slice).await;
        remaining = remaining.saturating_sub(slice);
    }

    !cancel.load(Ordering::Relaxed)
}

/// Adds up to 20% jitter so that agents reconnecting after a shared outage do
/// not all retry in lockstep.
fn with_jitter(delay: Duration) -> Duration {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos())
        .unwrap_or_default();

    delay + delay.mul_f64(f64::from(nanos % 1000) / 5000.0)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn jitter_stays_within_bounds() {
        let delay = Duration::from_secs(10);

        for _ in 0..100 {
            let jittered = with_jitter(delay);
            assert!(jittered >= delay);
            assert!(jittered <= delay * 2);
        }
    }

    #[test]
    fn reasons_are_labelled() {
        assert_eq!(Attempt::Completed.reason(), "eof");
        assert_eq!(Attempt::Failed(RecorderError::Stalled).reason(), "stall");
        assert_eq!(
            Attempt::Failed(RecorderError::NoVideoStream).reason(),
            "error"
        );
        assert_eq!(Attempt::Panicked.reason(), "panic");
    }

    fn config_with_backoff(reconnect_delay: u64, max_reconnect_delay: u64) -> Config {
        toml::from_str(&format!(
            r#"
video_directory = "/mnt/video/camera"
reconnect_delay = {reconnect_delay}
max_reconnect_delay = {max_reconnect_delay}

[stream]
url = "rtsp://example.com/live"
hls_segment_time = 6
hls_retained_segment_count = 10
"#
        ))
        .unwrap()
    }

    #[test]
    fn reconnect_backoff_grows_and_resets() {
        let config = config_with_backoff(60, 3600);

        assert_eq!(
            reconnect_delay(&config, 1, Duration::from_secs(1)),
            Duration::from_secs(60)
        );
        assert_eq!(
            reconnect_delay(&config, 3, Duration::from_secs(1)),
            Duration::from_secs(240)
        );

        // An attempt that ran for a while resets the backoff.
        assert_eq!(
            reconnect_delay(&config, 10, BACKOFF_RESET),
            Duration::from_secs(60)
        );
    }

    #[test]
    fn reconnect_backoff_is_capped_by_max_reconnect_delay() {
        // The configured maximum is honoured, however large.
        let config = config_with_backoff(60, 3600);
        assert_eq!(
            reconnect_delay(&config, 10, Duration::from_secs(1)),
            Duration::from_secs(3600)
        );

        // ...and enforced when it is below the exponential growth.
        let config = config_with_backoff(5, 10);
        assert_eq!(
            reconnect_delay(&config, 10, Duration::from_secs(1)),
            Duration::from_secs(10)
        );
    }
}
