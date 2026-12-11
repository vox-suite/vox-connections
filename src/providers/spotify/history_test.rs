use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    sync::Mutex,
    thread,
};

use chrono::{DateTime, Utc};
use serde_json::json;
use uuid::Uuid;

use super::*;
use crate::{
    Create, Delete, Page, Receipt, Record, SourceRef, StorageError, Update, Upsert, Upserted,
};

#[derive(Default)]
struct Store {
    checkpoint: Mutex<Option<HistoryCheckpoint>>,
    plays: Mutex<BTreeSet<String>>,
    fail_at: Mutex<Option<String>>,
}

#[async_trait::async_trait]
impl HistoryCheckpoints for Store {
    async fn load(&self) -> crate::Result<Option<HistoryCheckpoint>> {
        Ok(self.checkpoint.lock().unwrap().clone())
    }

    async fn save(
        &self,
        expected: Option<&HistoryCheckpoint>,
        next: &HistoryCheckpoint,
    ) -> crate::Result<()> {
        let mut state = self.checkpoint.lock().unwrap();
        if state.as_ref() != expected {
            return Err(StorageError::StaleSync);
        }
        *state = Some(next.clone());
        Ok(())
    }
}

#[async_trait::async_trait]
impl Storage for Store {
    async fn begin_sync(&self) -> crate::Result<i64> {
        Ok(1)
    }

    async fn upsert(&self, resource: &str, input: Upsert) -> crate::Result<Upserted> {
        let id = input.data["track_id"].as_str().unwrap();
        let mut fail = self.fail_at.lock().unwrap();
        if fail.as_deref() == Some(id) {
            *fail = None;
            return Err(StorageError::Backend);
        }
        let changed = self.plays.lock().unwrap().insert(input.provider_key);
        Ok(Upserted {
            changed,
            receipt: Receipt {
                source: SourceRef {
                    instance_id: Uuid::nil(),
                    resource: resource.into(),
                    record_id: Uuid::nil(),
                },
                revision: 1,
            },
        })
    }

    async fn create(&self, _: &str, _: Create) -> crate::Result<Receipt> {
        unreachable!()
    }
    async fn get(&self, _: &str, _: Uuid) -> crate::Result<Option<Record>> {
        unreachable!()
    }
    async fn list(&self, _: &str, _: Option<&str>, _: u32) -> crate::Result<Page> {
        unreachable!()
    }
    async fn update(&self, _: &str, _: Uuid, _: Update) -> crate::Result<Receipt> {
        unreachable!()
    }
    async fn delete(&self, _: &str, _: Uuid, _: Delete) -> crate::Result<Receipt> {
        unreachable!()
    }
}

fn profile() -> (String, Value) {
    ("/me".into(), json!({"account_id": "account"}))
}

fn plays(before: Option<i64>, ids: impl IntoIterator<Item = i64>) -> (String, Value) {
    let items: Vec<_> = ids
        .into_iter()
        .map(|id| {
            json!({
                "played_at": DateTime::<Utc>::from_timestamp_millis(id).unwrap().to_rfc3339(),
                "track": {"id": format!("track{id}"), "name": "Song", "artists": []},
            })
        })
        .collect();
    let mut path = "/me/player/recently-played?limit=50".to_owned();
    if let Some(before) = before {
        path.push_str(&format!("&before={before}"));
    }
    (path, json!({"items": items}))
}

/// Check actual cursor query strings while serving the fixture pages.
fn client(responses: Vec<(String, Value)>) -> (Client, thread::JoinHandle<()>) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::new("fixture", "http://127.0.0.1/callback").unwrap();
    client.api_url = format!("http://{}", server.local_addr().unwrap());
    let task = thread::spawn(move || {
        for (path, data) in responses {
            let (mut stream, _) = server.accept().unwrap();
            let mut line = String::new();
            let mut reader = BufReader::new(&stream);
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim_end(), format!("GET {path} HTTP/1.1"));
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            let body = data.to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (client, task)
}

#[tokio::test]
async fn catches_up_more_than_fifty_plays_and_retries_a_partly_written_page() {
    let store = Store::default();
    *store.checkpoint.lock().unwrap() = Some(HistoryCheckpoint::at(100));
    *store.fail_at.lock().unwrap() = Some("track160".into());

    let (api, server) = client(vec![
        profile(),
        plays(None, (172..=221).rev()),
        plays(Some(172), (122..=171).rev()),
        profile(),
        plays(Some(172), (122..=171).rev()),
        plays(Some(122), (80..=121).rev()),
        profile(),
        plays(None, (172..=221).rev()),
    ]);
    let spec = crate::providers::spotify::module_spec();
    let sync = spec
        .function::<crate::providers::spotify::SyncSongsPlayed>()
        .unwrap();
    let result = sync.invoke(&api, &store, "account", "token", &store).await;
    assert!(matches!(
        result,
        Err(ProviderError::Storage(StorageError::Backend))
    ));
    assert_eq!(
        store.load().await.unwrap(),
        Some(HistoryCheckpoint::Backfill {
            through_ms: Some(100),
            newest_ms: 221,
            before_ms: 172,
        })
    );
    sync.invoke(&api, &store, "account", "token", &store)
        .await
        .unwrap();
    assert_eq!(
        store.load().await.unwrap(),
        Some(HistoryCheckpoint::at(221))
    );
    assert_eq!(store.plays.lock().unwrap().len(), 122);
    let report = sync
        .invoke(&api, &store, "account", "token", &store)
        .await
        .unwrap();
    assert_eq!(report.changed, 0);
    assert_eq!(report.skipped, 0);
    server.join().unwrap();
}

#[tokio::test]
async fn unavailable_boundary_is_reported_and_new_plays_can_still_sync() {
    let store = Store::default();
    *store.checkpoint.lock().unwrap() = Some(HistoryCheckpoint::at(1));
    let (api, server) = client(vec![
        profile(),
        plays(None, (100..150).rev()),
        plays(Some(100), []),
        profile(),
        plays(None, [150, 149]),
    ]);
    assert!(matches!(
        api.sync(&store, "account", "token", &store).await,
        Err(ProviderError::HistoryGap)
    ));
    assert_eq!(
        store.load().await.unwrap(),
        Some(HistoryCheckpoint::at(149))
    );
    let report = api.sync(&store, "account", "token", &store).await.unwrap();
    assert_eq!(report.changed, 1);
    server.join().unwrap();
}

#[tokio::test]
async fn first_sync_imports_all_available_history_and_rejects_nonadvancing_pages() {
    let store = Store::default();
    let (api, server) = client(vec![
        profile(),
        plays(None, [60, 42]),
        plays(Some(42), [60, 42]),
        profile(),
        plays(Some(42), [40]),
        plays(Some(40), []),
    ]);
    assert!(matches!(
        api.sync(&store, "account", "token", &store).await,
        Err(ProviderError::Response)
    ));
    api.sync(&store, "account", "token", &store).await.unwrap();
    assert_eq!(store.load().await.unwrap(), Some(HistoryCheckpoint::at(60)));
    assert_eq!(store.plays.lock().unwrap().len(), 3);
    server.join().unwrap();
}
