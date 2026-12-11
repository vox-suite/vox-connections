use super::*;
use crate::providers::spotify::module_spec;

#[test]
fn lookup_requires_the_declared_handler_and_owner() {
    let mut spec = module_spec();
    assert!(spec.function::<GetSongsPlayed>().is_ok());
    assert!(spec.function::<SyncSongsPlayed>().is_ok());

    spec.functions = &FUNCTIONS[1..];
    assert!(matches!(
        spec.function::<GetSongsPlayed>(),
        Err(StorageError::NotFound)
    ));
    spec.id = "other".into();
    assert!(matches!(
        spec.function::<SyncSongsPlayed>(),
        Err(StorageError::NotFound)
    ));
}

#[tokio::test]
async fn read_delegates_only_the_playback_range_to_scoped_storage() {
    struct Reader;
    #[async_trait::async_trait]
    impl InstantRangeReader for Reader {
        async fn list_by_instant(
            &self,
            resource: &str,
            field: &str,
            range: std::ops::Range<DateTime<Utc>>,
            cursor: Option<&str>,
            limit: u32,
        ) -> Result<Page> {
            assert_eq!((resource, field), (PLAYBACK, "played_at"));
            assert_eq!(range.start.timestamp(), 0);
            assert_eq!(range.end.timestamp(), 100);
            assert_eq!(cursor, Some("previous-page"));
            assert_eq!(limit, 20);
            Ok(Page {
                records: Vec::new(),
                next_cursor: Some("next-page".into()),
            })
        }
    }
    let handler = module_spec().function::<GetSongsPlayed>().unwrap();
    let mut query = SongRange {
        instance_id: Uuid::nil(),
        start_at: DateTime::from_timestamp(0, 0).unwrap(),
        end_at: DateTime::from_timestamp(100, 0).unwrap(),
        cursor: Some("previous-page".into()),
        limit: None,
    };
    assert_eq!(
        handler
            .invoke(&Reader, &query)
            .await
            .unwrap()
            .next_cursor
            .as_deref(),
        Some("next-page")
    );
    query.end_at = query.start_at;
    assert!(matches!(
        handler.invoke(&Reader, &query).await,
        Err(StorageError::Invalid(_))
    ));
}

#[tokio::test]
async fn committed_play_projects_only_declared_activity_fields() {
    use crate::{Data, Receipt, SourceRef};
    let spec = module_spec();
    let handler = spec.function::<EmitSongsPlayedEvent>().unwrap();
    let export = &spec.exports[0];
    let stamp = DateTime::from_timestamp(0, 0).unwrap();
    let id = Uuid::new_v4();
    let receipt = Receipt {
        source: SourceRef {
            instance_id: Uuid::new_v4(),
            resource: PLAYBACK.into(),
            record_id: id,
        },
        revision: 4,
    };
    let mut record = Record {
        receipt: receipt.clone(),
        schema_version: 1,
        created_at: stamp,
        updated_at: stamp,
        data: serde_json::from_value(serde_json::json!({
            "title": "Track", "played_at": "2026-12-07T00:00:00Z", "track_id": "private"
        }))
        .unwrap(),
    };
    let (activity, guard) = handler
        .invoke(export, || {
            std::future::ready(Ok((Some(record.clone()), "guard")))
        })
        .await
        .unwrap();
    let activity = activity.unwrap();
    assert_eq!(guard, "guard");
    assert_eq!(activity.receipt, receipt);
    assert_eq!(
        serde_json::json!(activity.data),
        serde_json::json!({
            "title": "Track", "occurred_at": "2026-12-07T00:00:00Z"
        })
    );
    record.data = Data::new();
    let malformed = handler
        .invoke(export, || async { Ok((Some(record), ())) })
        .await;
    assert!(matches!(malformed, Err(StorageError::Invalid(_))));
    let missing = handler
        .invoke(export, || async { Ok((None, "guard")) })
        .await
        .unwrap();
    assert_eq!(missing, (None, "guard"));
}
