use crate::{Provider, StorageError, StorageResult};
use satori_common::{EventMetadata, OffsetTimestamp};
use tracing::{error, info};

pub async fn prune_events_older_than(
    storage: Provider,
    time: OffsetTimestamp,
) -> StorageResult<()> {
    info!("Getting event list");
    let event_filenames = storage.list_events().await?;

    let mut result = Ok(());

    // Filter the list of event filenames, removing those that we want to keep
    let event_files_to_delete: Vec<String> = event_filenames
        .into_iter()
        .filter(|event| match EventMetadata::from_filename(event) {
            Ok(metadata) => metadata.timestamp < time,
            Err(_) => {
                error!("Failed to parse metadata from filename");
                result = Err(StorageError::WorkflowPartialError);
                false
            }
        })
        .collect();

    // Delete all the events marked for deletion
    for filename in event_files_to_delete {
        info!("Pruning event: {}", filename);
        if let Err(err) = storage.delete_event_filename(&filename).await {
            error!("Failed to remove event file {filename}, reason: {err}");
            result = Err(StorageError::WorkflowPartialError);
        }
    }

    result
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::{EncryptionKey, KeyOperations};
    use satori_common::{Event, EventMetadata};
    use url::Url;

    async fn build_test_storage() -> Provider {
        let provider =
            Provider::new(Url::parse("memory:///").unwrap(), EncryptionKey::generate()).unwrap();

        provider
            .put_event(&Event {
                metadata: EventMetadata {
                    id: "test-1".into(),
                    timestamp: "2023-03-01T12:00:00Z".parse().unwrap(),
                },
                start: OffsetTimestamp::now(),
                end: OffsetTimestamp::now(),
                reasons: Default::default(),
                cameras: Default::default(),
            })
            .await
            .unwrap();

        provider
            .put_event(&Event {
                metadata: EventMetadata {
                    id: "test-2".into(),
                    timestamp: "2023-03-01T12:10:00Z".parse().unwrap(),
                },
                start: OffsetTimestamp::now(),
                end: OffsetTimestamp::now(),
                reasons: Default::default(),
                cameras: Default::default(),
            })
            .await
            .unwrap();

        provider
            .put_event(&Event {
                metadata: EventMetadata {
                    id: "test-3".into(),
                    timestamp: "2023-03-02T07:00:00Z".parse().unwrap(),
                },
                start: OffsetTimestamp::now(),
                end: OffsetTimestamp::now(),
                reasons: Default::default(),
                cameras: Default::default(),
            })
            .await
            .unwrap();

        provider
    }

    #[tokio::test]
    async fn test_prune_events_older_than_noop() {
        let provider = build_test_storage().await;

        prune_events_older_than(provider.clone(), "2023-03-01T09:00:00Z".parse().unwrap())
            .await
            .unwrap();

        let events = provider.list_events().await.unwrap();
        assert_eq!(events.len(), 3);
    }

    #[tokio::test]
    async fn test_prune_events_older_than() {
        let provider = build_test_storage().await;

        prune_events_older_than(provider.clone(), "2023-03-01T21:00:00Z".parse().unwrap())
            .await
            .unwrap();

        let events = provider.list_events().await.unwrap();
        assert_eq!(events.len(), 1);
    }
}
