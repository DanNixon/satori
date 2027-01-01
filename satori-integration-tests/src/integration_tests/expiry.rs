use crate::integration_tests::common::{
    AGENT_URLS, active_events, expired_events, list_keys, reset_bucket, trigger_event,
    truncated_now, wait_for_archived_event, wait_for_hls_segments, wait_for_no_active_events,
};
use satori_testing_utils::garage;
use std::time::Duration;
use tokio::time::{Instant, sleep};

#[tokio::test]
#[ignore]
async fn event_expires() {
    garage::set_credential_env_vars();

    wait_for_no_active_events().await;
    reset_bucket().await;

    wait_for_hls_segments(AGENT_URLS[0].1, 4).await;

    let timestamp = truncated_now();
    let id = "live-expiry-test";

    trigger_event(timestamp, id, "expiry test", &[AGENT_URLS[0].0], 4, 1).await;

    let event = wait_for_archived_event(timestamp, id).await;
    assert_eq!(event.metadata.id, id);

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if active_events().await == Some(0.0) && expired_events(id).await.unwrap_or(0.0) >= 1.0 {
            break;
        }

        assert!(
            Instant::now() < deadline,
            "timed out waiting for event {id} to expire"
        );
        sleep(Duration::from_millis(500)).await;
    }

    let keys = list_keys().await;
    assert!(
        keys.iter()
            .any(|key| key.starts_with("events/") && key.ends_with(&format!("_{id}.json"))),
        "expired event should remain archived in storage"
    );
}
