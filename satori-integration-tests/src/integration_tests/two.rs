use satori_testing_utils::{
    ARCHIVER_SERVICE_URL, DummyStreamParams, EVENT_PROCESSOR_STATE_DIR, EVENT_PROCESSOR_URL,
    TestEnvironment, dummy_stream_url,
};
use std::time::Duration;

#[tokio::test]
#[ignore]
async fn two() {
    let env = TestEnvironment::builder()
        .with_s3()
        .stream(
            "camera1",
            DummyStreamParams::new_ending_now(Duration::from_secs(6), 100),
        )
        .archiver_config(
            r#"
            url = "s3://satori/"
            encryption_key = [241, 82, 51, 229, 138, 74, 52, 87, 107, 37, 119, 249, 154, 52, 31, 64, 7, 107, 210, 255, 31, 171, 98, 129, 70, 163, 132, 168, 166, 75, 18, 88]
            "#,
        )
        .event_processor_config(format!(
            indoc::indoc!(
                r#"
                state_store = "{}"
                event_process_interval = 10  # seconds
                archive_retry_interval = 60  # seconds
                archive_failed_task_ttl = 600  # seconds
                event_ttl = 5  # seconds
                storage_api_urls = [ "{}" ]

                [triggers.fallback]
                cameras = ["camera1"]
                reason = "Unknown"
                pre = 60
                post = 60

                [[cameras]]
                name = "camera1"
                url = "{}"
                "#
            ),
            EVENT_PROCESSOR_STATE_DIR,
            ARCHIVER_SERVICE_URL,
            dummy_stream_url("camera1"),
        ))
        .start()
        .await;

    // Trigger an event via HTTP
    // 45s pre + 5s post covers 8 segments of the live 6s-segment stream.
    let http_client = reqwest::Client::new();
    http_client
        .post(format!("{EVENT_PROCESSOR_URL}/trigger"))
        .header("Content-Type", "application/json")
        .body(r#"{"id": "test", "reason": "test", "cameras": ["camera1"], "pre": 45, "post": 5 }"#)
        .send()
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_secs(2)).await;

    // Ensure event state file is not empty
    assert!(env.event_processor_state().await != "[]");

    tokio::time::sleep(Duration::from_secs(2)).await;

    // Check event metadata is stored in S3
    let s3_events = env
        .s3_bucket()
        .list("events/".to_string(), Some("/".to_string()))
        .await
        .unwrap();
    assert_eq!(s3_events[0].contents.len(), 1);

    // Check segments are stored in S3
    let s3_segments_camera1 = env
        .s3_bucket()
        .list("segments/camera1/".to_string(), Some("/".to_string()))
        .await
        .unwrap();
    assert_eq!(s3_segments_camera1[0].contents.len(), 8);

    // Wait for event to expire
    // <= post + ttl + interval
    tokio::time::sleep(Duration::from_secs(20)).await;

    // Ensure event state file is empty
    assert!(env.event_processor_state().await == "[]");

    env.shutdown().await;
}
