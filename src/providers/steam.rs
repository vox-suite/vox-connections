use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};
use url::Url;

use super::{
    Account, LinkedAccount, ProviderError, Result, SyncReport, Tokens, checked, field, get_json,
    http_client, store_snapshot,
};
use crate::{FieldType, Manifest, Storage};

pub const MODULE: &str = "steam";
pub const GAMES: &str = "games";

const OPENID: &str = "https://steamcommunity.com/openid/login";
const OPENID_NS: &str = "http://specs.openid.net/auth/2.0";
const IDENTIFIER_SELECT: &str = "http://specs.openid.net/auth/2.0/identifier_select";
const PLAYER_API: &str = "https://api.steampowered.com/IPlayerService";

mod functions;
pub use functions::*;

pub fn module_spec() -> crate::ModuleSpec {
    let mut spec = crate::ModuleSpec::connector(
        manifest(),
        "Steam",
        "Games and playtime",
        crate::Setup::OAUTH,
        Some((
            GAMES,
            crate::ActivityFields {
                title: "title",
                timestamp: "last_played_at",
            },
        )),
    );
    spec.functions = functions::FUNCTIONS;
    spec
}

pub fn manifest() -> Manifest {
    use FieldType::*;
    super::manifest(
        MODULE,
        GAMES,
        [
            ("title_id", field(Text, true, None)),
            ("title", field(Text, true, None)),
            (
                "last_played_at",
                field(Instant, false, Some("provider_last_played_at")),
            ),
            (
                "play_duration_seconds",
                field(Duration, false, Some("lifetime_playtime")),
            ),
            (
                "recent_play_duration_seconds",
                field(Duration, false, Some("playtime_in_last_two_weeks")),
            ),
        ],
    )
}

pub struct Client {
    http: reqwest::Client,
    key: reqwest::header::HeaderValue,
}

impl Client {
    pub fn new(key: &str) -> Result<Self> {
        let mut key = reqwest::header::HeaderValue::from_str(key.trim())
            .map_err(|_| ProviderError::Configuration)?;
        if key.is_empty() {
            return Err(ProviderError::Configuration);
        }
        key.set_sensitive(true);
        Ok(Self {
            http: http_client()?,
            key,
        })
    }

    pub fn authorization_url(&self, return_to: &Url) -> Result<Url> {
        if return_to.scheme() != "https"
            || !return_to.has_host()
            || !return_to.username().is_empty()
            || return_to.password().is_some()
            || return_to.fragment().is_some()
        {
            return Err(ProviderError::Configuration);
        }
        let realm = format!("{}/", return_to.origin().ascii_serialization());
        let mut url = Url::parse(OPENID).map_err(|_| ProviderError::Configuration)?;
        url.query_pairs_mut().extend_pairs([
            ("openid.ns", OPENID_NS),
            ("openid.mode", "checkid_setup"),
            ("openid.return_to", return_to.as_str()),
            ("openid.realm", &realm),
            ("openid.identity", IDENTIFIER_SELECT),
            ("openid.claimed_id", IDENTIFIER_SELECT),
        ]);
        Ok(url)
    }

    pub async fn link(
        &self,
        return_to: &Url,
        callback: &HashMap<String, String>,
    ) -> Result<LinkedAccount> {
        let id = validate_assertion(callback, return_to, Utc::now())?;
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(
                callback
                    .iter()
                    .filter(|(key, _)| key.starts_with("openid.") && key.as_str() != "openid.mode"),
            )
            .append_pair("openid.mode", "check_authentication")
            .finish();
        // Verify against Steam itself. The asserted endpoint is never used for the request.
        let response = checked(
            self.http
                .post(OPENID)
                .header(
                    reqwest::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .body(body)
                .send()
                .await
                .map_err(|_| ProviderError::Request)?,
        )?;
        let mut response = response;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| ProviderError::Request)? {
            if chunk.len() > 4096 - body.len() {
                return Err(ProviderError::Response);
            }
            body.extend_from_slice(&chunk);
        }
        let body = std::str::from_utf8(&body).map_err(|_| ProviderError::Response)?;
        if !body.lines().any(|line| line.trim() == "is_valid:true") {
            return Err(ProviderError::Authorization);
        }
        Ok(LinkedAccount {
            account: Account {
                id: id.to_owned(),
                display_name: None,
            },
            tokens: Tokens {
                access_token: String::new(),
                refresh_token: String::new(),
                expires_in: 0,
                refresh_expires_in: None,
            },
        })
    }

    pub async fn sync(&self, storage: &dyn Storage, account_id: &str) -> Result<SyncReport> {
        if !valid_steam_id(account_id) {
            return Err(ProviderError::Authorization);
        }
        let fence = storage.begin_sync().await?;
        let owned = self
            .player_request(
                "GetOwnedGames",
                json!({"steamid": account_id, "include_appinfo": true, "include_played_free_games": true}),
            )
            .await?;
        let recent = self
            .player_request("GetRecentlyPlayedGames", json!({"steamid": account_id}))
            .await?;
        let owned = games(&owned, "game_count")?;
        let recent = games(&recent, "total_count")?;
        let now = Utc::now();
        let mut snapshot = BTreeMap::new();
        for row in owned.iter().chain(recent) {
            let app = row["appid"]
                .as_u64()
                .and_then(|value| u32::try_from(value).ok())
                .filter(|id| *id > 0)
                .ok_or(ProviderError::Response)?;
            let game = snapshot.entry(app).or_insert_with(|| Game::new(app));
            game.apply(row, now);
        }
        let resource = &manifest().resources[0];
        let report = SyncReport {
            fetched: snapshot.len(),
            ..Default::default()
        };
        let rows = snapshot
            .into_iter()
            .map(|(id, game)| {
                let key = format!("{account_id}:{id}");
                let data = json!({
                    "title_id": id.to_string(),
                    "title": game.title,
                    "last_played_at": game.last_played_at,
                    "play_duration_seconds": game.total_seconds,
                    "recent_play_duration_seconds": game.recent_seconds,
                });
                Ok((
                    key,
                    resource.normalize(
                        serde_json::from_value(data).map_err(|_| ProviderError::Response)?,
                    )?,
                ))
            })
            .collect::<Result<_>>()?;
        store_snapshot(storage, resource, fence, rows, report).await
    }

    async fn player_request(&self, method: &str, params: Value) -> Result<Value> {
        get_json(
            self.http
                .get(format!("{PLAYER_API}/{method}/v1/"))
                .header("x-webapi-key", self.key.clone())
                .query(&[("input_json", params.to_string())]),
        )
        .await
    }
}

fn valid_steam_id(id: &str) -> bool {
    id.len() == 17 && id.bytes().all(|byte| byte.is_ascii_digit())
}

fn validate_assertion<'a>(
    callback: &'a HashMap<String, String>,
    return_to: &Url,
    now: DateTime<Utc>,
) -> Result<&'a str> {
    let get = |key| callback.get(key).map(String::as_str).unwrap_or_default();
    let required = [
        "op_endpoint",
        "claimed_id",
        "identity",
        "return_to",
        "response_nonce",
        "assoc_handle",
    ];
    if get("openid.ns") != OPENID_NS
        || get("openid.mode") != "id_res"
        || get("openid.op_endpoint") != OPENID
        || get("openid.return_to") != return_to.as_str()
        || get("openid.identity") != get("openid.claimed_id")
        || get("openid.assoc_handle").is_empty()
        || get("openid.sig").is_empty()
        || required
            .iter()
            .any(|key| !get("openid.signed").split(',').any(|signed| signed == *key))
    {
        return Err(ProviderError::Authorization);
    }
    let nonce = get("openid.response_nonce");
    let timestamp = nonce
        .get(..20)
        .filter(|_| nonce.len() > 20)
        .and_then(|time| DateTime::parse_from_rfc3339(time).ok())
        .ok_or(ProviderError::Authorization)?;
    if now - timestamp.with_timezone(&Utc) > TimeDelta::minutes(10)
        || timestamp.with_timezone(&Utc) - now > TimeDelta::minutes(1)
    {
        return Err(ProviderError::Authorization);
    }
    let claim = get("openid.claimed_id");
    claim
        .strip_prefix("https://steamcommunity.com/openid/id/")
        .or_else(|| claim.strip_prefix("http://steamcommunity.com/openid/id/"))
        .filter(|id| valid_steam_id(id))
        .ok_or(ProviderError::Authorization)
}

fn games<'a>(body: &'a Value, count_field: &str) -> Result<&'a [Value]> {
    let response = &body["response"];
    let count = response[count_field]
        .as_u64()
        .ok_or(ProviderError::Response)?;
    match &response["games"] {
        Value::Array(games) if games.len() as u64 == count => Ok(games),
        Value::Null if count == 0 => Ok(&[]),
        _ => Err(ProviderError::Response),
    }
}

struct Game {
    title: String,
    last_played_at: Option<DateTime<Utc>>,
    total_seconds: Option<String>,
    recent_seconds: Option<String>,
}

impl Game {
    fn new(id: u32) -> Self {
        Self {
            title: format!("Steam game {id}"),
            last_played_at: None,
            total_seconds: None,
            recent_seconds: None,
        }
    }

    fn apply(&mut self, row: &Value, now: DateTime<Utc>) {
        if let Some(title) = row["name"]
            .as_str()
            .filter(|name| !name.trim().is_empty() && !name.contains('\0'))
        {
            self.title = title.to_owned();
        }
        let timestamp = row["rtime_last_played"]
            .as_i64()
            .filter(|seconds| *seconds > 0)
            .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
            .filter(|played_at| *played_at <= now);
        self.last_played_at = self.last_played_at.max(timestamp);
        let seconds = |field: &str| {
            row[field]
                .as_i64()
                .filter(|minutes| *minutes >= 0)
                .and_then(|minutes| minutes.checked_mul(60))
                .map(|seconds| seconds.to_string())
        };
        if let Some(seconds) = seconds("playtime_forever") {
            self.total_seconds = Some(seconds);
        }
        if let Some(seconds) = seconds("playtime_2weeks") {
            self.recent_seconds = Some(seconds);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn withholds_unavailable_playtime_and_preserves_provider_timestamp() {
        let now = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let mut game = Game::new(10);
        game.apply(&json!({"appid": 10}), now);
        assert_eq!(game.last_played_at, None);
        assert_eq!(game.total_seconds, None);
        game.apply(
            &json!({"appid": 10, "playtime_forever": 10, "rtime_last_played": 1_700_000_000}),
            now,
        );
        game.apply(&json!({"appid": 10, "playtime_2weeks": 2}), now);
        assert_eq!(game.total_seconds.as_deref(), Some("600"));
        assert_eq!(game.recent_seconds.as_deref(), Some("120"));
        assert_eq!(game.last_played_at.unwrap().timestamp(), 1_700_000_000);
        assert!(games(&json!({"response": {}}), "game_count").is_err());
        assert!(
            games(&json!({"response": {"game_count": 0}}), "game_count")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn assertion_requires_the_expected_state_bearing_url_and_signed_fresh_nonce() {
        let now = DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let expected = Url::parse("https://vox.example/steam?state=expected").unwrap();
        let claim = "https://steamcommunity.com/openid/id/76561198000000001";
        let mut callback: HashMap<_, _> = [
            ("openid.ns", OPENID_NS),
            ("openid.mode", "id_res"),
            ("openid.op_endpoint", OPENID),
            ("openid.return_to", expected.as_str()),
            ("openid.identity", claim),
            ("openid.claimed_id", claim),
            ("openid.assoc_handle", "association"),
            ("openid.sig", "signature"),
            (
                "openid.signed",
                "op_endpoint,return_to,response_nonce,assoc_handle,claimed_id,identity",
            ),
            ("openid.response_nonce", "2026-12-01T11:59:00Znonce"),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
        assert_eq!(
            validate_assertion(&callback, &expected, now).unwrap(),
            "76561198000000001"
        );
        assert!(validate_assertion(&callback, &expected, now + TimeDelta::minutes(20)).is_err());
        callback.insert(
            "openid.return_to".into(),
            "https://vox.example/steam?state=other".into(),
        );
        assert!(validate_assertion(&callback, &expected, now).is_err());
    }
}
