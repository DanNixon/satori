use crate::integration_tests::common::{
    AGENT_URLS, event_bounds, reset_bucket, trigger_event, truncated_now, wait_for_archived_event,
    wait_for_decrypted_object, wait_for_hls_segments, wait_for_no_active_events,
};
use satori_testing_utils::garage;

#[tokio::test]
#[ignore]
async fn archive_event() {
    garage::set_credential_env_vars();

    wait_for_no_active_events().await;
    reset_bucket().await;

    for (_, url) in AGENT_URLS {
        wait_for_hls_segments(url, 6).await;
    }

    let timestamp = truncated_now();
    let id = "live-archive-test";
    let pre = 10;
    let post = 5;

    trigger_event(
        timestamp,
        id,
        "motion detected",
        &[AGENT_URLS[0].0, AGENT_URLS[1].0],
        pre,
        post,
    )
    .await;

    let event = wait_for_archived_event(timestamp, id).await;
    let (expected_start, expected_end) = event_bounds(timestamp, pre, post);

    assert_eq!(event.metadata.id, id);
    assert_eq!(event.metadata.timestamp, timestamp);
    assert_eq!(event.reasons.len(), 1);
    assert_eq!(event.reasons[0].timestamp, timestamp);
    assert_eq!(event.reasons[0].reason, "motion detected");
    assert_eq!(event.start, expected_start);
    assert_eq!(event.end, expected_end);
    assert_eq!(
        event
            .cameras
            .iter()
            .map(|camera| camera.name.as_str())
            .collect::<Vec<_>>(),
        vec![AGENT_URLS[0].0, AGENT_URLS[1].0],
    );

    for camera in &event.cameras {
        assert!(
            !camera.segment_list.is_empty(),
            "expected archived segments for {}",
            camera.name
        );

        for segment in &camera.segment_list {
            let key = format!("segments/{}/{}", camera.name, segment);
            let data = wait_for_decrypted_object(&key).await;
            assert!(
                data.len() > 188,
                "segment {key} should contain MPEG-TS data"
            );
            assert_eq!(
                data[0], 0x47,
                "segment {key} should start with a TS sync byte"
            );
        }
    }
}
