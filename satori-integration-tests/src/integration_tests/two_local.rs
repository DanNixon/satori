use satori_testing_utils::{
    ARCHIVER_SERVICE_URL, ARCHIVER_STORAGE_DIR, DummyStreamParams, EVENT_PROCESSOR_STATE_DIR,
    EVENT_PROCESSOR_URL, TestEnvironment, dummy_stream_url,
};
use std::time::Duration;

#[tokio::test]
#[ignore]
async fn two_local() {
    let env = TestEnvironment::builder()
        .stream(
            "camera1",
            DummyStreamParams::new_ending_now(Duration::from_secs(6), 100),
        )
        .archiver_config(format!(
            indoc::indoc!(
                r#"
                url = "file://{}"
                encryption_key = [241, 82, 51, 229, 138, 74, 52, 87, 107, 37, 119, 249, 154, 52, 31, 64, 7, 107, 210, 255, 31, 171, 98, 129, 70, 163, 132, 168, 166, 75, 18, 88]
                "#
            ),
            ARCHIVER_STORAGE_DIR,
        ))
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

    // Check event metadata is stored in local storage
    let event_files: Vec<_> = env
        .archiver_list_dir("events")
        .await
        .into_iter()
        .filter(|f| f.ends_with(".json"))
        .collect();
    assert_eq!(event_files.len(), 1);

    // Check segments are stored in local storage
    let segment_files: Vec<_> = env
        .archiver_list_dir("segments/camera1")
        .await
        .into_iter()
        .filter(|f| f.ends_with(".ts"))
        .collect();
    assert_eq!(segment_files.len(), 8);

    // Wait for event to expire
    // <= post + ttl + interval
    tokio::time::sleep(Duration::from_secs(20)).await;

    // Ensure event state file is empty
    assert!(env.event_processor_state().await == "[]");

    env.shutdown().await;
}
