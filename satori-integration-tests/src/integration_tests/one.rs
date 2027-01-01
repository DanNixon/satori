use satori_storage::{EncryptionKey, KeyOperations};
use satori_testing_utils::{
    ARCHIVER_SERVICE_URL, DummyStreamParams, EVENT_PROCESSOR_STATE_DIR, EVENT_PROCESSOR_URL,
    TestEnvironment, dummy_stream_url,
};
use std::time::Duration;

#[tokio::test]
#[ignore]
async fn one() {
    let env = TestEnvironment::builder()
        .with_s3()
        .stream(
            "camera1",
            DummyStreamParams::new("2023-01-01T00:00:00Z", Duration::from_secs(6), 100),
        )
        .stream(
            "camera2",
            DummyStreamParams::new("2023-01-01T00:00:01Z", Duration::from_secs(6), 100),
        )
        .stream(
            "camera3",
            DummyStreamParams::new("2023-01-01T00:00:02Z", Duration::from_secs(6), 100),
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
                cameras = ["camera1", "camera2", "camera3"]
                reason = "Unknown"
                pre = 60
                post = 60

                [[cameras]]
                name = "camera1"
                url = "{}"

                [[cameras]]
                name = "camera2"
                url = "{}"

                [[cameras]]
                name = "camera3"
                url = "{}"
                "#
            ),
            EVENT_PROCESSOR_STATE_DIR,
            ARCHIVER_SERVICE_URL,
            dummy_stream_url("camera1"),
            dummy_stream_url("camera2"),
            dummy_stream_url("camera3"),
        ))
        .start()
        .await;

    let encryption = EncryptionKey::from_bytes(&[
        241, 82, 51, 229, 138, 74, 52, 87, 107, 37, 119, 249, 154, 52, 31, 64, 7, 107, 210, 255,
        31, 171, 98, 129, 70, 163, 132, 168, 166, 75, 18, 88,
    ])
    .unwrap();

    // Trigger an event via HTTP
    let http_client = reqwest::Client::new();
    http_client
        .post(format!("{EVENT_PROCESSOR_URL}/trigger"))
        .header("Content-Type", "application/json")
        .body(r#"{"id": "test", "timestamp": "2023-01-01T00:02:15Z", "reason": "test", "cameras": ["camera1", "camera3"], "pre": 50, "post": 30 }"#)
        .send()
        .await
        .unwrap();

    // Give the system some time to process events and archive
    tokio::time::sleep(Duration::from_secs(5)).await;

    // Ensure event state file contains no events
    // Since event is in the past they should be pruned before ever reaching the state file
    assert_eq!(env.event_processor_state().await, r#"[]"#);

    // Check correct event metadata is stored in S3
    let s3_event = env
        .s3_bucket()
        .get_object("events/2023-01-01T00:02:15+00:00_test.json")
        .await
        .unwrap();
    let s3_event = encryption.decrypt(s3_event.bytes().to_owned()).unwrap();
    assert_eq!(
        s3_event,
        "{\n  \"metadata\": {\n    \"id\": \"test\",\n    \"timestamp\": \"2023-01-01T00:02:15Z\"\n  },\n  \"reasons\": [\n    {\n      \"timestamp\": \"2023-01-01T00:02:15Z\",\n      \"reason\": \"test\"\n    }\n  ],\n  \"start\": \"2023-01-01T00:01:25Z\",\n  \"end\": \"2023-01-01T00:02:45Z\",\n  \"cameras\": [\n    {\n      \"name\": \"camera1\",\n      \"segment_list\": [\n        \"2023-01-01T00_01_24+0000.ts\",\n        \"2023-01-01T00_01_30+0000.ts\",\n        \"2023-01-01T00_01_36+0000.ts\",\n        \"2023-01-01T00_01_42+0000.ts\",\n        \"2023-01-01T00_01_48+0000.ts\",\n        \"2023-01-01T00_01_54+0000.ts\",\n        \"2023-01-01T00_02_00+0000.ts\",\n        \"2023-01-01T00_02_06+0000.ts\",\n        \"2023-01-01T00_02_12+0000.ts\",\n        \"2023-01-01T00_02_18+0000.ts\",\n        \"2023-01-01T00_02_24+0000.ts\",\n        \"2023-01-01T00_02_30+0000.ts\",\n        \"2023-01-01T00_02_36+0000.ts\",\n        \"2023-01-01T00_02_42+0000.ts\"\n      ]\n    },\n    {\n      \"name\": \"camera3\",\n      \"segment_list\": [\n        \"2023-01-01T00_01_20+0000.ts\",\n        \"2023-01-01T00_01_26+0000.ts\",\n        \"2023-01-01T00_01_32+0000.ts\",\n        \"2023-01-01T00_01_38+0000.ts\",\n        \"2023-01-01T00_01_44+0000.ts\",\n        \"2023-01-01T00_01_50+0000.ts\",\n        \"2023-01-01T00_01_56+0000.ts\",\n        \"2023-01-01T00_02_02+0000.ts\",\n        \"2023-01-01T00_02_08+0000.ts\",\n        \"2023-01-01T00_02_14+0000.ts\",\n        \"2023-01-01T00_02_20+0000.ts\",\n        \"2023-01-01T00_02_26+0000.ts\",\n        \"2023-01-01T00_02_32+0000.ts\",\n        \"2023-01-01T00_02_38+0000.ts\",\n        \"2023-01-01T00_02_44+0000.ts\"\n      ]\n    }\n  ]\n}"
    );

    // Check correct segments are stored in S3
    let s3_segments_camera1 = env
        .s3_bucket()
        .list("segments/camera1/".to_string(), Some("/".to_string()))
        .await
        .unwrap();
    let s3_segments_camera1 = s3_segments_camera1[0]
        .contents
        .iter()
        .map(|s| s.key.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        s3_segments_camera1,
        vec![
            "segments/camera1/2023-01-01T00_01_24+0000.ts",
            "segments/camera1/2023-01-01T00_01_30+0000.ts",
            "segments/camera1/2023-01-01T00_01_36+0000.ts",
            "segments/camera1/2023-01-01T00_01_42+0000.ts",
            "segments/camera1/2023-01-01T00_01_48+0000.ts",
            "segments/camera1/2023-01-01T00_01_54+0000.ts",
            "segments/camera1/2023-01-01T00_02_00+0000.ts",
            "segments/camera1/2023-01-01T00_02_06+0000.ts",
            "segments/camera1/2023-01-01T00_02_12+0000.ts",
            "segments/camera1/2023-01-01T00_02_18+0000.ts",
            "segments/camera1/2023-01-01T00_02_24+0000.ts",
            "segments/camera1/2023-01-01T00_02_30+0000.ts",
            "segments/camera1/2023-01-01T00_02_36+0000.ts",
            "segments/camera1/2023-01-01T00_02_42+0000.ts",
        ]
    );

    env.shutdown().await;
}
