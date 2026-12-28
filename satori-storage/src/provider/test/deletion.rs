use crate::Provider;
use bytes::Bytes;
use satori_common::{Event, EventMetadata, OffsetTimestamp};

pub(crate) async fn test_delete_event(provider: Provider) {
    let event1 = Event {
        metadata: EventMetadata {
            id: "test-1".into(),
            timestamp: OffsetTimestamp::now(),
        },
        start: OffsetTimestamp::now(),
        end: OffsetTimestamp::now(),
        reasons: Default::default(),
        cameras: Default::default(),
    };

    let event2 = Event {
        metadata: EventMetadata {
            id: "test-2".into(),
            timestamp: OffsetTimestamp::now(),
        },
        start: OffsetTimestamp::now(),
        end: OffsetTimestamp::now(),
        reasons: Default::default(),
        cameras: Default::default(),
    };

    provider.put_event(&event1).await.unwrap();
    provider.put_event(&event2).await.unwrap();

    provider.delete_event(&event1).await.unwrap();

    let mut events = provider.list_events().await.unwrap();
    events.sort();
    assert_eq!(events, vec![event2.metadata.filename()]);
}

pub(crate) async fn test_delete_event_filename(provider: Provider) {
    let event1 = Event {
        metadata: EventMetadata {
            id: "test-1".into(),
            timestamp: OffsetTimestamp::now(),
        },
        start: OffsetTimestamp::now(),
        end: OffsetTimestamp::now(),
        reasons: Default::default(),
        cameras: Default::default(),
    };

    let event2 = Event {
        metadata: EventMetadata {
            id: "test-2".into(),
            timestamp: OffsetTimestamp::now(),
        },
        start: OffsetTimestamp::now(),
        end: OffsetTimestamp::now(),
        reasons: Default::default(),
        cameras: Default::default(),
    };

    provider.put_event(&event1).await.unwrap();
    provider.put_event(&event2).await.unwrap();

    provider
        .delete_event_filename(&event1.metadata.filename())
        .await
        .unwrap();

    let mut events = provider.list_events().await.unwrap();
    events.sort();
    assert_eq!(events, vec![event2.metadata.filename()]);
}

pub(crate) async fn test_delete_segment(provider: Provider) {
    provider
        .put_segment("camera1", "1.ts", Bytes::default())
        .await
        .unwrap();
    provider
        .put_segment("camera1", "2.ts", Bytes::default())
        .await
        .unwrap();
    provider
        .put_segment("camera1", "3.ts", Bytes::default())
        .await
        .unwrap();

    assert_eq!(
        provider.list_segments("camera1").await.unwrap(),
        vec!["1.ts".to_owned(), "2.ts".to_owned(), "3.ts".to_owned(),]
    );

    provider.delete_segment("camera1", "2.ts").await.unwrap();

    assert_eq!(
        provider.list_segments("camera1").await.unwrap(),
        vec!["1.ts".to_owned(), "3.ts".to_owned()]
    );
}

pub(crate) async fn test_delete_last_segment_deletes_camera(provider: Provider) {
    provider
        .put_segment("camera1", "1.ts", Bytes::default())
        .await
        .unwrap();

    assert_eq!(provider.list_cameras().await.unwrap(), vec!["camera1"]);

    assert_eq!(
        provider.list_segments("camera1").await.unwrap(),
        vec!["1.ts".to_owned()]
    );

    provider.delete_segment("camera1", "1.ts").await.unwrap();

    assert!(provider.list_cameras().await.unwrap().is_empty());
}
