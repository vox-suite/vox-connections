use super::*;
use crate::{
    ModuleSpec, Receipt, SourceRef,
    providers::{devrev, github, google, playstation, steam, youtube},
};
use serde_json::json;

fn specs() -> [ModuleSpec; 7] {
    [
        playstation::module_spec(),
        google::Kind::Calendar.module_spec(),
        google::Kind::Gmail.module_spec(),
        devrev::module_spec(),
        github::module_spec(),
        steam::module_spec(),
        youtube::module_spec(),
    ]
}

struct Reader(Record);

#[async_trait::async_trait]
impl RecordReader for Reader {
    async fn get(&self, resource: &str, id: Uuid) -> Result<Option<Record>> {
        assert_eq!(resource, self.0.receipt.source.resource);
        Ok((id == self.0.receipt.source.record_id).then(|| self.0.clone()))
    }

    async fn list(&self, resource: &str, cursor: Option<&str>, limit: u32) -> Result<Page> {
        assert_eq!(resource, self.0.receipt.source.resource);
        assert_eq!((cursor, limit), (Some("previous"), 10));
        Ok(Page {
            records: vec![self.0.clone()],
            next_cursor: Some("next".into()),
        })
    }
}

fn record(spec: &ModuleSpec) -> Record {
    let now = DateTime::from_timestamp(0, 0).unwrap();
    let mut data = Data::from_iter([("private_metadata".into(), json!("private"))]);
    if let Some(fields) = spec.exports.first().and_then(|export| export.activity) {
        data.insert(fields.title.into(), json!("Public title"));
        data.insert(fields.timestamp.into(), json!(now));
    }
    Record {
        receipt: Receipt {
            source: SourceRef {
                instance_id: Uuid::new_v4(),
                resource: spec.resources[0].name.clone(),
                record_id: Uuid::new_v4(),
            },
            revision: 4,
        },
        schema_version: 1,
        data,
        created_at: now,
        updated_at: now,
    }
}

#[tokio::test]
async fn registered_handlers_read_and_project_the_declared_resource_for_every_connector() {
    for spec in specs() {
        spec.validate().unwrap();
        let row = record(&spec);
        let reader = Reader(row.clone());
        let query = RecordQuery {
            instance_id: row.receipt.source.instance_id,
            record_id: None,
            cursor: Some("previous".into()),
            limit: Some(10),
        };
        for registration in spec.functions {
            let id = registration.descriptor.id;
            match registration.descriptor.operation {
                FunctionOperation::Read => {
                    let handler = spec.named_function::<ReadRecords>(id).unwrap();
                    let result = json!(handler.invoke(&reader, &query).await.unwrap());
                    assert_eq!(result["records"][0]["data"]["private_metadata"], "private");
                    assert_eq!(result["next_cursor"], "next");
                    assert_eq!(result["resource"], row.receipt.source.resource);
                    let invalid = RecordQuery {
                        record_id: Some(Uuid::new_v4()),
                        ..query.clone()
                    };
                    assert!(handler.invoke(&reader, &invalid).await.is_err());
                    let single = RecordQuery {
                        cursor: None,
                        limit: None,
                        ..invalid
                    };
                    assert!(
                        handler
                            .invoke(&reader, &single)
                            .await
                            .unwrap()
                            .page
                            .records
                            .is_empty()
                    );
                    assert!(spec.named_function::<ProjectRecords>(id).is_err());
                }
                FunctionOperation::Project => {
                    let export = &spec.exports[0];
                    let handler = spec.named_function::<ProjectRecords>(id).unwrap();
                    let page = handler.invoke(&reader, export, &query).await.unwrap();
                    assert_eq!(page.next_cursor.as_deref(), Some("next"));
                    assert_eq!(page.schema, ACTIVITY_SCHEMA);
                    assert_eq!(page.records.len(), 1);
                    assert_eq!(page.records[0]["title"], "Public title");
                    assert!(page.records[0].get("private_metadata").is_none());
                    let (activity, guard) = spec
                        .activity_function(export)
                        .unwrap()
                        .invoke(export, || async { Ok((Some(row.clone()), 123)) })
                        .await
                        .unwrap();
                    let Some(ActivityChange::Upsert(projected)) = activity else {
                        panic!("expected projection for {}", spec.id)
                    };
                    assert_eq!(guard, 123);
                    assert_eq!(projected.data, page.records[0]);
                    assert_eq!(projected.receipt, row.receipt);
                }
                FunctionOperation::Status => {
                    let status = spec.named_function::<CheckStatus>(id).unwrap();
                    let query = StatusQuery {
                        instance_id: Some(row.receipt.source.instance_id),
                    };
                    let response = status
                        .invoke(&query, || async {
                            Ok::<_, StorageError>(vec![
                                StatusSource {
                                    instance_id: row.receipt.source.instance_id,
                                    state: "idle".into(),
                                    last_synced_at: None,
                                },
                                StatusSource {
                                    instance_id: Uuid::new_v4(),
                                    state: "running".into(),
                                    last_synced_at: None,
                                },
                            ])
                        })
                        .await
                        .unwrap();
                    assert_eq!(
                        json!(response),
                        json!({"sources": [{"state":"idle", "last_synced_at": null}]})
                    );
                }
                _ => {}
            }
        }
    }
}

#[tokio::test]
async fn calendar_cancellation_with_only_a_source_id_withdraws_the_existing_projection() {
    let spec = google::Kind::Calendar.module_spec();
    let export = &spec.exports[0];
    let mut row = record(&spec);
    row.data = serde_json::from_value(json!({"event_id":"removed", "status":"cancelled"})).unwrap();
    let receipt = row.receipt.clone();
    let (change, guard) = spec
        .activity_function(export)
        .unwrap()
        .invoke(export, || async { Ok((Some(row), 123)) })
        .await
        .unwrap();
    assert_eq!(change, Some(ActivityChange::Withdraw(receipt)));
    assert_eq!(guard, 123);
}

#[test]
fn ingest_handlers_are_scoped_to_their_owning_module() {
    assert!(
        playstation::module_spec()
            .function::<playstation::SyncGames>()
            .is_ok()
    );
    assert!(
        google::Kind::Calendar
            .module_spec()
            .function::<google::SyncCalendar>()
            .is_ok()
    );
    assert!(
        google::Kind::Calendar
            .module_spec()
            .function::<google::SyncInbox>()
            .is_err()
    );
    assert!(
        google::Kind::Gmail
            .module_spec()
            .function::<google::SyncInbox>()
            .is_ok()
    );
    assert!(devrev::module_spec().function::<devrev::SyncWork>().is_ok());
    assert!(
        github::module_spec()
            .function::<github::SyncRepositories>()
            .is_ok()
    );
    assert!(
        steam::module_spec()
            .function::<steam::SyncPlaytime>()
            .is_ok()
    );
    assert!(
        youtube::module_spec()
            .function::<youtube::ImportHistory>()
            .is_ok()
    );
}
