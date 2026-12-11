use super::*;
use crate::providers::pagination::test_support::{Server, Store, query};
use std::sync::{Arc, Mutex};

fn client(server: &Server) -> Client {
    let mut client = Client::new("fixture", "fixture").unwrap();
    client.profile_url = format!("{}/account", server.url);
    client.gmail_url = server.url.clone();
    client.calendar_url = format!("{}/events", server.url);
    client
}

#[tokio::test]
async fn calendar_resumes_the_same_window_and_reads_past_eight_pages() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&calls);
    let server = Server::start(move |url| {
        if url.path() == "/account" {
            return (200, json!({"sub":"account"}));
        }
        let n: usize = query(url, "pageToken")
            .unwrap_or_else(|| "0".into())
            .parse()
            .unwrap();
        captured.lock().unwrap().push((
            n,
            query(url, "timeMin").unwrap(),
            query(url, "timeMax").unwrap(),
        ));
        (
            200,
            json!({"items":[{"id":format!("event{n}"),"status":"cancelled"}],"nextPageToken":(n<10).then(||(n+1).to_string())}),
        )
    });
    let store = Store::default();
    *store.fail_once.lock().unwrap() = Some("event8".into());
    let api = client(&server);
    let spec = Kind::Calendar.module_spec();
    let sync = spec.function::<SyncCalendar>().unwrap();
    assert!(
        sync.invoke(&api, &store, "account", "token", &store)
            .await
            .is_err()
    );
    assert_eq!(store.rows.lock().unwrap().len(), 8);
    let report = sync
        .invoke(&api, &store, "account", "token", &store)
        .await
        .unwrap();
    assert_eq!(report.changed, 3);
    assert_eq!(store.rows.lock().unwrap().len(), 11);
    assert_eq!(store.load().await.unwrap(), None);
    let calls = calls.lock().unwrap();
    assert_eq!(
        calls.iter().map(|call| call.0).collect::<Vec<_>>(),
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 8, 9, 10]
    );
    assert!(
        calls
            .iter()
            .all(|call| call.1 == calls[0].1 && call.2 == calls[0].2)
    );
}

#[tokio::test]
async fn calendar_detects_a_cycle_and_resets_the_cursor() {
    let server = Server::start(|url| {
        if url.path() == "/account" {
            return (200, json!({"sub":"account"}));
        }
        let next = match query(url, "pageToken").as_deref() {
            Some("A") => "B",
            _ => "A",
        };
        (200, json!({"items":[],"nextPageToken":next}))
    });
    let store = Store::default();
    assert!(matches!(
        client(&server)
            .sync(Kind::Calendar, &store, "account", "token", &store)
            .await,
        Err(ProviderError::Response)
    ));
    assert_eq!(store.load().await.unwrap(), None);
}

#[tokio::test]
async fn gmail_resumes_message_pages_then_fetches_all_incremental_pages() {
    let paths = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&paths);
    let server = Server::start(move |url| {
        let body = match url.path() {
            "/account" => json!({"sub":"account"}),
            "/profile" => json!({"historyId":"100"}),
            "/messages" => {
                let token = query(url, "pageToken");
                captured.lock().unwrap().push(format!("messages-{token:?}"));
                if token.is_none() {
                    json!({"messages":(0..25).map(|i|json!({"id":format!("m{i}")})).collect::<Vec<_>>(),"nextPageToken":"older"})
                } else {
                    json!({"messages":[{"id":"m25"}]})
                }
            }
            "/history" => {
                assert_eq!(query(url, "startHistoryId").as_deref(), Some("100"));
                let token = query(url, "pageToken");
                captured.lock().unwrap().push(format!("history-{token:?}"));
                if token.is_none() {
                    json!({"history":[{"messages":[{"id":"m26"}]}],"nextPageToken":"changes","historyId":"110"})
                } else {
                    json!({"history":[{"labelsAdded":[{"message":{"id":"m27"}}]}],"historyId":"111"})
                }
            }
            path if path.starts_with("/messages/") => {
                json!({"id":&path[10..],"internalDate":"1000"})
            }
            _ => unreachable!(),
        };
        (200, body)
    });
    let store = Store::default();
    *store.fail_once.lock().unwrap() = Some("m25".into());
    let api = client(&server);
    let spec = Kind::Gmail.module_spec();
    let sync = spec.function::<SyncInbox>().unwrap();
    assert!(
        sync.invoke(&api, &store, "account", "token", &store)
            .await
            .is_err()
    );
    assert_eq!(store.rows.lock().unwrap().len(), 25);
    sync.invoke(&api, &store, "account", "token", &store)
        .await
        .unwrap();
    sync.invoke(&api, &store, "account", "token", &store)
        .await
        .unwrap();
    assert_eq!(store.rows.lock().unwrap().len(), 28);
    assert_eq!(store.load().await.unwrap().unwrap()["history_id"], "111");
    assert_eq!(
        *paths.lock().unwrap(),
        [
            "messages-None",
            "messages-Some(\"older\")",
            "messages-Some(\"older\")",
            "history-None",
            "history-Some(\"changes\")"
        ]
    );
}

#[tokio::test]
async fn gmail_rebuilds_after_an_expired_history_id() {
    let store = Store::default();
    *store.state.lock().unwrap() = Some(json!({"mode":"changes","history_id":"5","page":null}));
    let server = Server::start(|url| match url.path() {
        "/account" => (200, json!({"sub":"account"})),
        "/history" => (404, json!({})),
        "/profile" => (200, json!({"historyId":"200"})),
        "/messages" => (200, json!({})),
        _ => unreachable!(),
    });
    client(&server)
        .sync(Kind::Gmail, &store, "account", "token", &store)
        .await
        .unwrap();
    assert_eq!(store.load().await.unwrap().unwrap()["history_id"], "200");
}

#[tokio::test]
async fn gmail_resumes_metadata_downloads_within_a_bulk_history_record() {
    let store = Store::default();
    *store.state.lock().unwrap() = Some(json!({"mode":"changes","history_id":"1","page":null}));
    *store.fail_once.lock().unwrap() = Some("m030".into());
    let reads = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&reads);
    let server = Server::start(move |url| match url.path() {
        "/account" => (200, json!({"sub":"account"})),
        "/history" => (
            200,
            json!({"historyId":"2","history":[{"messages":(0..65).map(|id|json!({"id":format!("m{id:03}")})).collect::<Vec<_>>()}]}),
        ),
        path => {
            let id = path.strip_prefix("/messages/").unwrap();
            observed.lock().unwrap().push(id.to_owned());
            (200, json!({"id":id,"internalDate":"1000"}))
        }
    });
    let api = client(&server);
    assert!(
        api.sync(Kind::Gmail, &store, "account", "token", &store)
            .await
            .is_err()
    );
    assert_eq!(
        store.load().await.unwrap().unwrap()["details"]["processed"],
        25
    );
    reads.lock().unwrap().clear();
    api.sync(Kind::Gmail, &store, "account", "token", &store)
        .await
        .unwrap();
    assert_eq!(reads.lock().unwrap().first().unwrap(), "m025");
    assert_eq!(store.rows.lock().unwrap().len(), 65);
    assert_eq!(store.load().await.unwrap().unwrap()["history_id"], "2");
}
