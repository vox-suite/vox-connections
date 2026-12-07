use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeDelta, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::{Host, Url};
use uuid::Uuid;

use super::{
    Account, LinkedAccount, ProviderError, Result, SyncReport, Tokens, field, form, get_json,
    http_client, provider_id, store_snapshot, token_json,
};
use crate::{Data, FieldType, Manifest, Resource, Storage};

pub const MODULE: &str = "spotify";
pub const PLAYBACK: &str = "playback";

const SCOPE: &str = "user-read-recently-played";
const HISTORY_LIMIT: usize = 50;

pub fn module_spec() -> crate::ModuleSpec {
    crate::ModuleSpec::connector(
        manifest(),
        "Spotify",
        "Listening history",
        crate::Setup::OAUTH,
        Some((
            PLAYBACK,
            crate::ActivityFields {
                title: "title",
                timestamp: "played_at",
            },
        )),
    )
}

pub fn manifest() -> Manifest {
    use FieldType::*;
    let mut artists = field(List, true, None);
    artists.items = Some(Box::new(field(Text, true, None)));
    super::manifest(
        MODULE,
        PLAYBACK,
        [
            ("track_id", field(Text, true, None)),
            ("title", field(Text, true, None)),
            (
                "played_at",
                field(Instant, true, Some("provider_played_at")),
            ),
            ("artists", artists),
            ("album", field(Text, false, None)),
            (
                "track_duration_ms",
                field(Integer, false, Some("track_length_ms")),
            ),
            ("spotify_url", field(Url, true, None)),
        ],
    )
}

pub struct Client {
    http: reqwest::Client,
    client_id: String,
    redirect: String,
    accounts_url: String,
    api_url: String,
}

/// Keep this server-side, bound to the initiating Vox user. Consume it once on callback.
#[derive(Serialize, Deserialize)]
pub struct Authorization {
    url: String,
    state: String,
    verifier: String,
    expires_at: DateTime<Utc>,
}

impl Authorization {
    pub fn url(&self) -> &str {
        &self.url
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: u64,
    scope: Option<String>,
}

impl Client {
    pub fn new(client_id: &str, redirect: &str) -> Result<Self> {
        let url = Url::parse(redirect).map_err(|_| ProviderError::Configuration)?;
        let loopback = match url.host() {
            Some(Host::Ipv4(addr)) => addr.is_loopback(),
            Some(Host::Ipv6(addr)) => addr.is_loopback(),
            _ => false,
        };
        if !provider_id(client_id)
            || !url.has_host()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
        {
            return Err(ProviderError::Configuration);
        }
        Ok(Self {
            http: http_client()?,
            client_id: client_id.to_owned(),
            redirect: redirect.to_owned(),
            accounts_url: "https://accounts.spotify.com".into(),
            api_url: "https://api.spotify.com/v1".into(),
        })
    }

    pub fn authorize(&self) -> Result<Authorization> {
        let nonce = || format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let state = nonce();
        let verifier = nonce();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let url = Url::parse_with_params(
            &format!("{}/authorize", self.accounts_url),
            [
                ("client_id", self.client_id.as_str()),
                ("redirect_uri", self.redirect.as_str()),
                ("response_type", "code"),
                ("scope", SCOPE),
                ("state", &state),
                ("code_challenge_method", "S256"),
                ("code_challenge", &challenge),
            ],
        )
        .map_err(|_| ProviderError::Configuration)?;
        Ok(Authorization {
            url: url.into(),
            state,
            verifier,
            expires_at: Utc::now() + TimeDelta::minutes(10),
        })
    }

    pub async fn link(
        &self,
        auth: Authorization,
        state: &str,
        code: &str,
    ) -> Result<LinkedAccount> {
        if auth.state != state || Utc::now() >= auth.expires_at || code.trim().is_empty() {
            return Err(ProviderError::Authorization);
        }
        let tokens = self
            .exchange(
                &[
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("redirect_uri", &self.redirect),
                    ("code_verifier", &auth.verifier),
                    ("client_id", &self.client_id),
                ],
                None,
            )
            .await?;
        let account = self.account(&tokens.access_token).await?;
        Ok(LinkedAccount { account, tokens })
    }

    pub async fn refresh(&self, refresh_token: &str) -> Result<Tokens> {
        self.exchange(
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("client_id", &self.client_id),
            ],
            Some(refresh_token),
        )
        .await
    }

    async fn exchange(
        &self,
        params: &[(&str, &str)],
        previous_refresh: Option<&str>,
    ) -> Result<Tokens> {
        let response: TokenResponse = token_json(
            self.http
                .post(format!("{}/api/token", self.accounts_url))
                .header(
                    reqwest::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .body(form(params)),
        )
        .await?;
        let refresh_token = response
            .refresh_token
            .or_else(|| previous_refresh.map(str::to_owned))
            .filter(|value| !value.trim().is_empty())
            .ok_or(ProviderError::Response)?;
        if response.access_token.trim().is_empty()
            || !(1..=366 * 86400).contains(&response.expires_in)
        {
            return Err(ProviderError::Response);
        }
        if response
            .scope
            .as_deref()
            .is_some_and(|scope| !scope.split_whitespace().any(|name| name == SCOPE))
        {
            return Err(ProviderError::ReconnectRequired);
        }
        Ok(Tokens {
            access_token: response.access_token,
            refresh_token,
            expires_in: response.expires_in,
            refresh_expires_in: None,
        })
    }

    async fn account(&self, token: &str) -> Result<Account> {
        let profile: Value = get_json(
            self.http
                .get(format!("{}/me", self.api_url))
                .bearer_auth(token),
        )
        .await?;
        let id = profile["account_id"]
            .as_str()
            .filter(|id| provider_id(id))
            .ok_or(ProviderError::Response)?;
        Ok(Account {
            id: id.to_owned(),
            display_name: profile["display_name"].as_str().map(str::to_owned),
        })
    }

    /// Store the newest playback window for the account originally linked to this instance.
    pub async fn sync(
        &self,
        storage: &dyn Storage,
        account_id: &str,
        token: &str,
    ) -> Result<SyncReport> {
        let fence = storage.begin_sync().await?;
        if self.account(token).await?.id != account_id {
            return Err(ProviderError::AccountMismatch);
        }
        let body: Value = get_json(
            self.http
                .get(format!("{}/me/player/recently-played", self.api_url))
                .query(&[("limit", HISTORY_LIMIT)])
                .bearer_auth(token),
        )
        .await?;
        let items = body["items"]
            .as_array()
            .filter(|items| items.len() <= HISTORY_LIMIT)
            .ok_or(ProviderError::Response)?;
        let manifest = manifest();
        let resource = &manifest.resources[0];
        let rows: Vec<_> = items
            .iter()
            .filter_map(|item| playback(resource, account_id, item))
            .collect();
        let report = SyncReport {
            fetched: items.len(),
            changed: 0,
            skipped: items.len() - rows.len(),
        };
        store_snapshot(storage, resource, fence, rows, report).await
    }
}

fn playback(resource: &Resource, account_id: &str, item: &Value) -> Option<(String, Data)> {
    let track = item.get("track")?;
    let id = track
        .pointer("/linked_from/id")
        .and_then(Value::as_str)
        .or_else(|| track["id"].as_str())
        .filter(|id| provider_id(id))?;
    let played = DateTime::parse_from_rfc3339(item["played_at"].as_str()?)
        .ok()?
        .with_timezone(&Utc);
    let played = played
        .with_nanosecond(played.timestamp_subsec_micros() * 1_000)?
        .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true);
    let artists: Vec<_> = track["artists"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|artist| artist["name"].as_str())
        .take(1024)
        .collect();
    let data = json!({
        "track_id": id,
        "title": track["name"].as_str().filter(|name| !name.is_empty()).unwrap_or("Music"),
        "played_at": played,
        "artists": artists,
        "album": track["album"]["name"].as_str(),
        "track_duration_ms": track["duration_ms"].as_i64().filter(|ms| *ms >= 0).map(|ms| ms.to_string()),
        "spotify_url": format!("https://open.spotify.com/track/{id}"),
    });
    let key = format!("{account_id}:{id}:{played}");
    Some((
        key,
        resource
            .normalize(serde_json::from_value(data).ok()?)
            .ok()?,
    ))
}
