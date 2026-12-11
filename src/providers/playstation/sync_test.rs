use super::*;
use crate::providers::pagination::test_support::{Server, Store, query};

fn client(server: &Server) -> Client {
    let mut client = Client::new("fixture", "fixture", "https://fixture.local/callback").unwrap();
    client.api_url = server.url.clone();
    client
}

#[tokio::test]
async fn sync_games_resumes_an_offset_and_reads_beyond_twenty_pages() {
    let server = Server::start(|url| {
        if url.path().contains("userProfile") {
            return (200, json!({"isMe":true,"onlineId":"player"}));
        }
        let offset: u64 = query(url, "offset").unwrap().parse().unwrap();
        (
            200,
            json!({"titles":[{"titleId":format!("G{offset}"),"name":"Game","playDuration":"PT1H"}],"nextOffset":(offset<24).then_some(offset+1)}),
        )
    });
    let store = Store::default();
    let api = client(&server);
    let spec = module_spec();
    let sync = spec.function::<SyncGames>().unwrap();
    *store.fail_once.lock().unwrap() = Some("42:G12".into());
    assert!(
        sync.invoke(&api, &store, "42", "token", &store)
            .await
            .is_err()
    );
    assert_eq!(store.load().await.unwrap(), Some(json!(12)));
    let report = sync
        .invoke(&api, &store, "42", "token", &store)
        .await
        .unwrap();
    assert_eq!(report.fetched, 13);
    assert_eq!(store.rows.lock().unwrap().len(), 25);
    assert_eq!(store.load().await.unwrap(), None);
}

#[tokio::test]
async fn repeated_offsets_fail_without_advancing_past_a_bad_page() {
    let server = Server::start(|url| {
        if url.path().contains("userProfile") {
            return (200, json!({"isMe":true,"onlineId":"player"}));
        }
        (200, json!({"titles":[],"nextOffset":0}))
    });
    let store = Store::default();
    assert!(matches!(
        client(&server).sync(&store, "42", "token", &store).await,
        Err(ProviderError::Response)
    ));
    assert_eq!(store.load().await.unwrap(), None);
}
