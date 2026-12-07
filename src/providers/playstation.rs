use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

use super::{
    Account, LinkedAccount, ProviderError, Result, SyncReport, Tokens, checked, field, form,
    get_json, http_client, provider_id, store_snapshot, token_json,
};
use crate::{Data, FieldType, Manifest, Resource, Storage};

pub const MODULE: &str = "playstation";
pub const GAMES: &str = "games";

const SCOPE: &str = "psn:mobile.v2.core psn:clientapp";
const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 20;

pub fn module_spec() -> crate::ModuleSpec {
    crate::ModuleSpec::connector(
        manifest(),
        "PlayStation",
        "Console activity",
        crate::Setup {
            help: Some(
                "Sign in to PlayStation, open the token page, and copy the NPSSO credential.",
            ),
            help_url: Some("https://ca.account.sony.com/api/v1/ssocookie"),
            help_url_label: Some("Open token page"),
            ..crate::Setup::credential("npsso", "PlayStation NPSSO")
        },
        Some((
            GAMES,
            crate::ActivityFields {
                title: "title",
                timestamp: "last_played_at",
            },
        )),
    )
}

pub fn manifest() -> Manifest {
    use FieldType::*;
    super::manifest(
        MODULE,
        GAMES,
        [
            ("title_id", field(Text, true, None)),
            ("title", field(Text, true, None)),
            ("platform", field(Text, true, None)),
            ("category", field(Text, true, None)),
            ("image_url", field(Url, false, None)),
            (
                "first_played_at",
                field(Instant, false, Some("provider_first_played_at")),
            ),
            (
                "last_played_at",
                field(Instant, false, Some("provider_last_played_at")),
            ),
            (
                "play_duration_seconds",
                field(Duration, true, Some("lifetime_playtime")),
            ),
            (
                "play_count",
                field(Integer, false, Some("lifetime_play_count")),
            ),
        ],
    )
}

pub struct Client {
    http: reqwest::Client,
    client_id: String,
    client_secret: String,
    redirect: Url,
    auth_url: String,
    api_url: String,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: String,
    expires_in: u64,
    refresh_token_expires_in: u64,
    id_token: Option<String>,
    scope: String,
}

impl Client {
    /// Use credentials and a redirect URI authorized for this Sony client.
    pub fn new(client_id: &str, client_secret: &str, redirect: &str) -> Result<Self> {
        let redirect = Url::parse(redirect).map_err(|_| ProviderError::Configuration)?;
        if !provider_id(client_id)
            || client_secret.trim().is_empty()
            || !redirect.has_host()
            || !redirect.username().is_empty()
            || redirect.password().is_some()
            || redirect.query().is_some()
            || redirect.fragment().is_some()
        {
            return Err(ProviderError::Configuration);
        }
        Ok(Self {
            http: http_client()?,
            client_id: client_id.to_owned(),
            client_secret: client_secret.to_owned(),
            redirect,
            auth_url: "https://ca.account.sony.com/api/authz/v3/oauth".into(),
            api_url: "https://m.np.playstation.com".into(),
        })
    }

    pub async fn link(&self, npsso: &str) -> Result<LinkedAccount> {
        if npsso.len() != 64
            || !npsso
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(ProviderError::Authorization);
        }
        let response = self
            .http
            .get(format!("{}/authorize", self.auth_url))
            .query(&[
                ("access_type", "offline"),
                ("client_id", &self.client_id),
                ("redirect_uri", self.redirect.as_str()),
                ("response_type", "code"),
                ("scope", SCOPE),
            ])
            .header(reqwest::header::COOKIE, format!("npsso={npsso}"))
            .send()
            .await
            .map_err(|_| ProviderError::Request)?;
        if !response.status().is_redirection() {
            checked(response)?;
            return Err(ProviderError::ReconnectRequired);
        }
        let mut redirect = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| Url::parse(value).ok())
            .ok_or(ProviderError::Response)?;
        let code = redirect
            .query_pairs()
            .find(|(key, value)| key == "code" && !value.is_empty())
            .map(|(_, value)| value.into_owned())
            .ok_or(ProviderError::ReconnectRequired)?;
        redirect.set_query(None);
        if redirect != self.redirect {
            return Err(ProviderError::Authorization);
        }
        let (tokens, identity) = self
            .exchange(&[
                ("code", &code),
                ("grant_type", "authorization_code"),
                ("redirect_uri", self.redirect.as_str()),
                ("token_format", "jwt"),
            ])
            .await?;
        let id = account_subject(identity.as_deref().ok_or(ProviderError::Response)?)?;
        let account = self.account(&id, &tokens.access_token).await?;
        Ok(LinkedAccount { account, tokens })
    }

    pub async fn refresh(&self, refresh_token: &str) -> Result<Tokens> {
        let (tokens, _) = self
            .exchange(&[
                ("refresh_token", refresh_token),
                ("grant_type", "refresh_token"),
                ("scope", SCOPE),
                ("token_format", "jwt"),
            ])
            .await?;
        Ok(tokens)
    }

    async fn exchange(&self, params: &[(&str, &str)]) -> Result<(Tokens, Option<String>)> {
        let response: TokenResponse = token_json(
            self.http
                .post(format!("{}/token", self.auth_url))
                .basic_auth(&self.client_id, Some(&self.client_secret))
                .header(
                    reqwest::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .body(form(params)),
        )
        .await?;
        if response.access_token.trim().is_empty()
            || response.refresh_token.trim().is_empty()
            || !(1..=86400).contains(&response.expires_in)
            || !(1..=31_536_000).contains(&response.refresh_token_expires_in)
            || !response
                .scope
                .split_whitespace()
                .any(|value| value == "psn:mobile.v2.core")
        {
            return Err(ProviderError::Response);
        }
        Ok((
            Tokens {
                access_token: response.access_token,
                refresh_token: response.refresh_token,
                expires_in: response.expires_in,
                refresh_expires_in: Some(response.refresh_token_expires_in),
            },
            response.id_token,
        ))
    }

    async fn account(&self, id: &str, token: &str) -> Result<Account> {
        if !valid_account_id(id) {
            return Err(ProviderError::Authorization);
        }
        let profile: Value = get_json(
            self.http
                .get(format!(
                    "{}/api/userProfile/v1/internal/users/{id}/profiles",
                    self.api_url
                ))
                .bearer_auth(token),
        )
        .await?;
        if profile["isMe"].as_bool() != Some(true) {
            return Err(ProviderError::AccountMismatch);
        }
        let display_name = profile["onlineId"]
            .as_str()
            .filter(|name| !name.is_empty() && name.len() <= 128)
            .ok_or(ProviderError::Response)?;
        Ok(Account {
            id: id.to_owned(),
            display_name: Some(display_name.to_owned()),
        })
    }

    /// Store PSN's lifetime totals for PS5 and PS4 titles in the linked account.
    pub async fn sync(
        &self,
        storage: &dyn Storage,
        account_id: &str,
        token: &str,
    ) -> Result<SyncReport> {
        let fence = storage.begin_sync().await?;
        self.account(account_id, token).await?;
        let manifest = manifest();
        let resource = &manifest.resources[0];
        let mut offset = 0;
        let mut rows = Vec::new();
        let mut report = SyncReport::default();
        for _ in 0..MAX_PAGES {
            let body: Value = get_json(
                self.http
                    .get(format!("{}/api/gamelist/v2/users/me/titles", self.api_url))
                    .query(&[
                        ("limit", PAGE_SIZE.to_string().as_str()),
                        ("offset", offset.to_string().as_str()),
                        ("categories", "ps5_native_game,ps4_game"),
                    ])
                    .bearer_auth(token),
            )
            .await?;
            let titles = body["titles"]
                .as_array()
                .or_else(|| body.as_array())
                .filter(|titles| titles.len() <= PAGE_SIZE)
                .ok_or(ProviderError::Response)?;
            report.fetched += titles.len();
            for title in titles {
                match game(resource, account_id, title)? {
                    Some(row) => rows.push(row),
                    None => report.skipped += 1,
                }
            }
            match &body["nextOffset"] {
                Value::Null => return store_snapshot(storage, resource, fence, rows, report).await,
                next => {
                    offset = next
                        .as_u64()
                        .filter(|next| *next > offset)
                        .ok_or(ProviderError::Response)?
                }
            }
        }
        Err(ProviderError::Response)
    }
}

fn valid_account_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 32 && id.bytes().all(|byte| byte.is_ascii_digit())
}

fn account_subject(token: &str) -> Result<String> {
    // The ID token is received directly from the token endpoint over TLS. The profile confirms ownership.
    let payload = token.split('.').nth(1).ok_or(ProviderError::Response)?;
    let decoded = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| ProviderError::Response)?;
    let identity: Value = serde_json::from_slice(&decoded).map_err(|_| ProviderError::Response)?;
    identity["sub"]
        .as_str()
        .filter(|id| valid_account_id(id))
        .map(str::to_owned)
        .ok_or(ProviderError::Response)
}

fn game(resource: &Resource, account_id: &str, item: &Value) -> Result<Option<(String, Data)>> {
    let duration = &item["playDuration"];
    if duration.is_null() {
        return Ok(None);
    }
    let duration = duration_seconds(duration).ok_or(ProviderError::Response)?;
    let id = ["titleId", "npTitleId", "conceptId"]
        .into_iter()
        .filter_map(|key| item[key].as_str())
        .find(|id| provider_id(id))
        .ok_or(ProviderError::Response)?;
    let name = item["name"]
        .as_str()
        .or_else(|| item["titleName"].as_str())
        .filter(|name| !name.trim().is_empty())
        .ok_or(ProviderError::Response)?;
    let category = item["category"].as_str().unwrap_or("unknown");
    let platform = item["platform"].as_str().unwrap_or(category);
    let platform = match platform.to_ascii_lowercase() {
        name if name.contains("ps5") => "PS5",
        name if name.contains("ps4") => "PS4",
        _ => platform,
    };
    let optional = |kind: FieldType, value: &Value| kind.normalize(value);
    let data = json!({
        "title_id": id,
        "title": name,
        "platform": platform,
        "category": category,
        "image_url": optional(FieldType::Url, item.get("imageUrl").or_else(|| item.get("localizedImageUrl")).unwrap_or(&Value::Null)),
        "first_played_at": optional(FieldType::Instant, &item["firstPlayedDateTime"]),
        "last_played_at": optional(FieldType::Instant, &item["lastPlayedDateTime"]),
        "play_duration_seconds": duration.to_string(),
        "play_count": item["playCount"].as_i64().filter(|n| *n >= 0).map(|n| n.to_string()),
    });
    let data = serde_json::from_value(data).map_err(|_| ProviderError::Response)?;
    Ok(Some((
        format!("{account_id}:{id}"),
        resource.normalize(data)?,
    )))
}

// PSN returns either seconds or an ISO 8601 time duration.
fn duration_seconds(value: &Value) -> Option<i64> {
    if let Some(seconds) = value.as_i64().or_else(|| value.as_str()?.parse().ok()) {
        return (seconds >= 0).then_some(seconds);
    }
    let mut duration = value.as_str()?.strip_prefix("PT")?;
    if duration.is_empty() {
        return None;
    }
    let mut seconds = 0i64;
    for (unit, multiplier) in [('H', 3600), ('M', 60), ('S', 1)] {
        if let Some((number, rest)) = duration.split_once(unit) {
            if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            seconds = seconds.checked_add(number.parse::<i64>().ok()?.checked_mul(multiplier)?)?;
            duration = rest;
        }
    }
    duration.is_empty().then_some(seconds)
}
