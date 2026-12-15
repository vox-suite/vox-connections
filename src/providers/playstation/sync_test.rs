use super::*;
use crate::providers::pagination::test_support::{Server, Store, query};

#[test]
fn sony_app_callback_accepts_the_returned_root_slash_only() {
    let expected = Url::parse(PS_APP_CALLBACK).unwrap();
    assert!(matches_callback(&expected, &expected));
    for (callback, matches) in [
        ("com.scee.psxandroid.scecompcall://redirect/", true),
        ("com.scee.psxandroid.scecompcall://redirect.evil/", false),
        ("com.scee.psxandroid.scecompcall://redirect/other", false),
        (
            "com.scee.psxandroid.scecompcall://redirect/#fragment",
            false,
        ),
        ("com.scee.psxandroid.scecompcall://name@redirect/", false),
        ("com.scee.psxandroid.scecompcall://redirect:8080/", false),
        ("https://redirect/", false),
    ] {
        assert_eq!(
            matches_callback(&expected, &Url::parse(callback).unwrap()),
            matches
        );
    }
    assert!(!matches_callback(
        &Url::parse("https://fixture.local/callback").unwrap(),
        &Url::parse("https://fixture.local/callback/").unwrap(),
    ));
}

fn client(server: &Server) -> Client {
    let mut client = Client::new("fixture", "fixture", "https://fixture.local/callback").unwrap();
    client.api_url = server.url.clone();
    client
}

#[tokio::test]
async fn browser_login_exchanges_a_slash_callback_and_still_rejects_expired_tokens() {
    let mut attempts = 0;
    let server = Server::start_with_headers(move |url| match url.path() {
        "/authorize" => {
            assert_eq!(query(url, "redirect_uri").as_deref(), Some(PS_APP_CALLBACK));
            attempts += 1;
            let query = if attempts == 1 {
                "code=fixture-code"
            } else {
                "error=login_required"
            };
            (
                302,
                vec![("Location", format!("{PS_APP_CALLBACK}/?{query}"))],
                Value::Null,
            )
        }
        "/token" => {
            let subject = URL_SAFE_NO_PAD.encode(br#"{"sub":"42"}"#);
            (
                200,
                vec![],
                json!({"access_token":"fixture-access","refresh_token":"fixture-refresh",
                "expires_in":3600,"refresh_token_expires_in":7200,"id_token":format!("header.{subject}.sig"),
                "scope": SCOPE}),
            )
        }
        "/api/userProfile/v1/internal/users/42/profiles" => {
            (200, vec![], json!({"isMe":true,"onlineId":"fixture"}))
        }
        _ => panic!("unexpected PlayStation fixture request"),
    });
    let mut client = Client::new("fixture", "fixture", PS_APP_CALLBACK).unwrap();
    client.auth_url = server.url.clone();
    client.api_url = server.url.clone();
    let linked = client.link(&"a".repeat(64)).await.unwrap();
    assert_eq!(linked.account.id, "42");
    assert!(matches!(
        client.link(&"b".repeat(64)).await,
        Err(ProviderError::ReconnectRequired)
    ));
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
