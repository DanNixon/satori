use jiff::SignedDuration;
use reqwest::Client;
use satori_common::{Event, OffsetTimestamp};
use satori_storage::{EncryptionKey, KeyOperations};
use satori_testing_utils::garage;
use std::time::Duration;
use tokio::time::{Instant, sleep};

pub const BUCKET_NAME: &str = "satori-integration";
pub const EVENT_PROCESSOR_URL: &str = "http://localhost:8000";
pub const EVENT_PROCESSOR_METRICS_URL: &str = "http://localhost:9090/metrics";
pub const AGENT_URLS: [(&str, &str); 2] = [
    ("camera1", "http://localhost:8001"),
    ("camera2", "http://localhost:8002"),
];

pub const ENCRYPTION_KEY_BYTES: [u8; 32] = [
    241, 82, 51, 229, 138, 74, 52, 87, 107, 37, 119, 249, 154, 52, 31, 64, 7, 107, 210, 255, 31,
    171, 98, 129, 70, 163, 132, 168, 166, 75, 18, 88,
];

pub fn encryption_key() -> EncryptionKey {
    EncryptionKey::from_bytes(&ENCRYPTION_KEY_BYTES).unwrap()
}

pub fn truncated_now() -> OffsetTimestamp {
    format!("{:.0}", OffsetTimestamp::now()).parse().unwrap()
}

pub async fn reset_bucket() {
    let bucket = garage::bucket(BUCKET_NAME);
    garage::clear_bucket(&bucket).await;
}

pub async fn wait_for_hls_segments(base_url: &str, min_segments: usize) {
    let client = Client::new();
    let deadline = Instant::now() + Duration::from_secs(120);

    loop {
        if let Ok(response) = client
            .get(format!("{base_url}/hls/stream.m3u8"))
            .send()
            .await
            && response.status().is_success()
            && let Ok(body) = response.bytes().await
            && let Ok(playlist) = satori_common::parse_m3u8_media_playlist(&body)
            && playlist.segments.len() >= min_segments
        {
            return;
        }

        assert!(
            Instant::now() < deadline,
            "timed out waiting for at least {min_segments} HLS segment(s) from {base_url}"
        );
        sleep(Duration::from_millis(500)).await;
    }
}

pub async fn trigger_event(
    timestamp: OffsetTimestamp,
    id: &str,
    reason: &str,
    cameras: &[&str],
    pre: u64,
    post: u64,
) {
    let response = Client::new()
        .post(format!("{EVENT_PROCESSOR_URL}/trigger"))
        .json(&serde_json::json!({
            "id": id,
            "timestamp": timestamp.to_string(),
            "reason": reason,
            "cameras": cameras,
            "pre": pre,
            "post": post,
        }))
        .send()
        .await
        .expect("trigger request should complete");

    assert!(
        response.status().is_success(),
        "trigger request failed with status {}",
        response.status()
    );
}

async fn get_decrypted_object(key: &str) -> Option<Vec<u8>> {
    let bucket = garage::bucket(BUCKET_NAME);
    let object = bucket.get_object(key).await.ok()?;
    if object.status_code() != 200 {
        return None;
    }
    let decrypted = encryption_key()
        .decrypt(object.bytes().to_owned())
        .expect("stored object should decrypt");
    Some(decrypted.to_vec())
}

pub async fn list_keys() -> Vec<String> {
    let bucket = garage::bucket(BUCKET_NAME);
    let mut keys = Vec::new();

    for page in bucket.list(String::new(), None).await.unwrap() {
        keys.extend(page.contents.into_iter().map(|object| object.key));
    }

    keys.sort();
    keys
}

pub async fn wait_for_archived_event(timestamp: OffsetTimestamp, id: &str) -> Event {
    let key = format!("events/{:.0}_{}.json", timestamp, id);
    let deadline = Instant::now() + Duration::from_secs(30);

    loop {
        if let Some(data) = get_decrypted_object(&key).await {
            return serde_json::from_slice(&data).expect("archived event should be valid JSON");
        }

        assert!(
            Instant::now() < deadline,
            "timed out waiting for archived event {key}"
        );
        sleep(Duration::from_millis(500)).await;
    }
}

pub async fn wait_for_decrypted_object(key: &str) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(30);

    loop {
        if let Some(data) = get_decrypted_object(key).await {
            return data;
        }

        assert!(
            Instant::now() < deadline,
            "timed out waiting for archived object {key}"
        );
        sleep(Duration::from_millis(500)).await;
    }
}

async fn metric_value(metric: &str, id: Option<&str>) -> Option<f64> {
    let body = Client::new()
        .get(EVENT_PROCESSOR_METRICS_URL)
        .send()
        .await
        .ok()?
        .text()
        .await
        .ok()?;

    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let name = line
            .split('{')
            .next()
            .unwrap_or(line)
            .split_whitespace()
            .next()?;
        if name != metric {
            continue;
        }

        if let Some(id) = id
            && !line.contains(&format!("id=\"{id}\""))
        {
            continue;
        }

        return line.split_whitespace().last()?.parse().ok();
    }

    None
}

pub async fn active_events() -> Option<f64> {
    metric_value("satori_eventprocessor_active_events", None).await
}

pub async fn expired_events(id: &str) -> Option<f64> {
    metric_value("satori_eventprocessor_expired_events", Some(id)).await
}

pub async fn wait_for_no_active_events() {
    let deadline = Instant::now() + Duration::from_secs(30);

    loop {
        let active = active_events().await;
        if active == Some(0.0) {
            return;
        }

        assert!(
            Instant::now() < deadline,
            "timed out waiting for no active events, last value: {active:?}"
        );
        sleep(Duration::from_millis(500)).await;
    }
}

pub fn event_bounds(
    timestamp: OffsetTimestamp,
    pre: u64,
    post: u64,
) -> (OffsetTimestamp, OffsetTimestamp) {
    (
        timestamp - SignedDuration::from_secs(pre as i64),
        timestamp + SignedDuration::from_secs(post as i64),
    )
}
