use satori_testing_utils::{
    ARCHIVER_SERVICE_URL, DummyStreamParams, EVENT_PROCESSOR_STATE_DIR, EVENT_PROCESSOR_URL,
    TestEnvironment, dummy_stream_url,
};
use std::time::Duration;

/// Minimal end-to-end proof of concept test running against the Tilt/ctlptl
/// managed environment.
#[tokio::test]
#[ignore]
async fn poc() {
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
                pre = 10
                post = 5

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

    let http_client = reqwest::Client::new();
    let response = http_client
        .post(format!("{EVENT_PROCESSOR_URL}/trigger"))
        .header("Content-Type", "application/json")
        .body(r#"{"id": "poc", "reason": "poc", "cameras": ["camera1"], "pre": 10, "post": 5 }"#)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());

    // Give the event processor and archiver time to archive the event.
    tokio::time::sleep(Duration::from_secs(5)).await;

    let events = env
        .s3_bucket()
        .list("events/".to_string(), Some("/".to_string()))
        .await
        .unwrap();
    assert!(!events[0].contents.is_empty());

    env.shutdown().await;
}
