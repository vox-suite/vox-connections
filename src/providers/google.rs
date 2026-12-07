use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, NaiveDate, SecondsFormat, TimeDelta, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;

use super::{
    Account, LinkedAccount, ProviderError, Result, SyncReport, Tokens, field, form, get_json,
    http_client, provider_id, store_snapshot, token_json,
};
use crate::{Data, FieldType, Manifest, Storage};

const GMAIL_API: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
const CALENDAR_API: &str = "https://www.googleapis.com/calendar/v3/calendars/primary/events";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const GMAIL_LIMIT: usize = 25;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Gmail,
    Calendar,
}

impl Kind {
    pub fn module(self) -> &'static str {
        match self {
            Self::Gmail => "gmail",
            Self::Calendar => "google_calendar",
        }
    }

    pub fn resource(self) -> &'static str {
        match self {
            Self::Gmail => "messages",
            Self::Calendar => "events",
        }
    }

    fn scope(self) -> &'static str {
        match self {
            Self::Gmail => "https://www.googleapis.com/auth/gmail.metadata",
            Self::Calendar => "https://www.googleapis.com/auth/calendar.events.readonly",
        }
    }

    pub fn module_spec(self) -> crate::ModuleSpec {
        let (label, description, activity) = match self {
            Self::Calendar => (
                "Google Calendar",
                "Calendar events",
                Some(crate::ActivityFields {
                    title: "title",
                    timestamp: "start_at",
                }),
            ),
            Self::Gmail => ("Gmail", "Message metadata", None),
        };
        crate::ModuleSpec::connector(
            self.manifest(),
            label,
            description,
            crate::Setup::OAUTH,
            activity.map(|fields| (self.resource(), fields)),
        )
    }

    pub fn manifest(self) -> Manifest {
        use FieldType::*;
        let module = self.module();
        let resource = self.resource();
        match self {
            Self::Gmail => {
                let mut labels = field(List, true, None);
                labels.items = Some(Box::new(field(Text, true, None)));
                super::manifest(
                    module,
                    resource,
                    [
                        ("message_id", field(Text, true, None)),
                        ("thread_id", field(Text, false, None)),
                        ("title", field(Text, true, Some("subject"))),
                        ("sender", field(Text, false, Some("from_header"))),
                        (
                            "received_at",
                            field(Instant, true, Some("gmail_internal_date")),
                        ),
                        ("labels", labels),
                    ],
                )
            }
            Self::Calendar => super::manifest(
                module,
                resource,
                [
                    ("event_id", field(Text, true, None)),
                    ("title", field(Text, true, None)),
                    ("start_at", field(Instant, false, None)),
                    ("end_at", field(Instant, false, None)),
                    ("start_date", field(Date, false, None)),
                    (
                        "end_date",
                        field(Date, false, Some("exclusive_all_day_end")),
                    ),
                    ("all_day", field(Boolean, true, None)),
                    ("status", field(Text, true, None)),
                    ("location", field(Text, false, None)),
                ],
            ),
        }
    }
}

pub struct Client {
    http: reqwest::Client,
    client_id: String,
    secret: String,
}

#[derive(Serialize, Deserialize)]
pub struct Authorization {
    state: String,
    verifier: String,
    redirect: String,
    expires_at: DateTime<Utc>,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: u64,
    scope: Option<String>,
}

impl Client {
    pub fn new(client_id: &str, secret: &str) -> Result<Self> {
        if !provider_id(client_id) || secret.trim().is_empty() {
            return Err(ProviderError::Configuration);
        }
        Ok(Self {
            http: http_client()?,
            client_id: client_id.to_owned(),
            secret: secret.to_owned(),
        })
    }

    pub fn authorize(
        &self,
        kind: Kind,
        redirect: &Url,
        state: String,
    ) -> Result<(Url, Authorization)> {
        let verifier = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let scope = format!("openid email {}", kind.scope());
        let url = Url::parse_with_params(
            "https://accounts.google.com/o/oauth2/v2/auth",
            [
                ("client_id", self.client_id.as_str()),
                ("redirect_uri", redirect.as_str()),
                ("response_type", "code"),
                ("scope", scope.as_str()),
                ("state", &state),
                ("access_type", "offline"),
                ("prompt", "consent"),
                ("code_challenge_method", "S256"),
                ("code_challenge", &challenge),
            ],
        )
        .map_err(|_| ProviderError::Configuration)?;
        Ok((
            url,
            Authorization {
                state,
                verifier,
                redirect: redirect.to_string(),
                expires_at: Utc::now() + TimeDelta::minutes(10),
            },
        ))
    }

    pub async fn link(
        &self,
        kind: Kind,
        auth: Authorization,
        state: &str,
        code: &str,
    ) -> Result<LinkedAccount> {
        if auth.state != state || auth.expires_at <= Utc::now() {
            return Err(ProviderError::Authorization);
        }
        let tokens = self
            .exchange(
                kind,
                &[
                    ("grant_type", "authorization_code"),
                    ("redirect_uri", &auth.redirect),
                    ("code", code),
                    ("code_verifier", &auth.verifier),
                ],
                None,
            )
            .await?;
        let account = self.account(&tokens.access_token).await?;
        Ok(LinkedAccount { account, tokens })
    }

    pub async fn refresh(&self, kind: Kind, refresh: &str) -> Result<Tokens> {
        self.exchange(
            kind,
            &[("grant_type", "refresh_token"), ("refresh_token", refresh)],
            Some(refresh),
        )
        .await
    }

    async fn exchange(
        &self,
        kind: Kind,
        params: &[(&str, &str)],
        prior_refresh: Option<&str>,
    ) -> Result<Tokens> {
        let mut fields = vec![
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.secret.as_str()),
        ];
        fields.extend_from_slice(params);
        let response: TokenResponse = token_json(
            self.http
                .post(TOKEN_URL)
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(form(&fields)),
        )
        .await?;
        if match response.scope.as_deref() {
            Some(scope) => !scope.split_whitespace().any(|value| value == kind.scope()),
            None => prior_refresh.is_none(),
        } {
            return Err(ProviderError::Authorization);
        }
        Ok(Tokens {
            access_token: response.access_token,
            refresh_token: response
                .refresh_token
                .or_else(|| prior_refresh.map(str::to_owned))
                .filter(|value| !value.is_empty())
                .ok_or(ProviderError::ReconnectRequired)?,
            expires_in: response.expires_in,
            refresh_expires_in: None,
        })
    }

    async fn account(&self, access: &str) -> Result<Account> {
        let value: Value = get_json(
            self.http
                .get("https://openidconnect.googleapis.com/v1/userinfo")
                .bearer_auth(access),
        )
        .await?;
        let id = value["sub"]
            .as_str()
            .filter(|id| provider_id(id))
            .ok_or(ProviderError::Response)?;
        Ok(Account {
            id: id.to_owned(),
            display_name: value["email"].as_str().map(str::to_owned),
        })
    }

    pub async fn sync(
        &self,
        kind: Kind,
        storage: &dyn Storage,
        account: &str,
        access: &str,
    ) -> Result<SyncReport> {
        let fence = storage.begin_sync().await?;
        if self.account(access).await?.id != account {
            return Err(ProviderError::AccountMismatch);
        }
        let (fetched, rows) = match kind {
            Kind::Gmail => self.gmail(access).await?,
            Kind::Calendar => self.calendar(access).await?,
        };
        let report = SyncReport {
            fetched,
            skipped: fetched - rows.len(),
            changed: 0,
        };
        store_snapshot(storage, &kind.manifest().resources[0], fence, rows, report).await
    }

    async fn gmail(&self, access: &str) -> Result<(usize, Vec<(String, Data)>)> {
        let list: Value = get_json(
            self.http
                .get(format!("{GMAIL_API}/messages"))
                .query(&[("maxResults", GMAIL_LIMIT)])
                .bearer_auth(access),
        )
        .await?;
        let items = list["messages"].as_array().map_or(&[][..], Vec::as_slice);
        if items.len() > GMAIL_LIMIT {
            return Err(ProviderError::Response);
        }
        let mut rows = Vec::with_capacity(items.len());
        for item in items {
            let Some(id) = item["id"].as_str().filter(|id| provider_id(id)) else {
                continue;
            };
            let response = self
                .http
                .get(format!("{GMAIL_API}/messages/{id}"))
                .query(&[
                    ("format", "metadata"),
                    ("metadataHeaders", "Subject"),
                    ("metadataHeaders", "From"),
                ])
                .bearer_auth(access)
                .send()
                .await
                .map_err(|_| ProviderError::Request)?;
            // A message can be deleted between listing it and reading its headers.
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                continue;
            }
            let message: Value = super::decode_json(super::checked(response)?).await?;
            if let Some(row) = gmail_row(id, &message) {
                rows.push(row);
            }
        }
        Ok((items.len(), rows))
    }

    async fn calendar(&self, access: &str) -> Result<(usize, Vec<(String, Data)>)> {
        let now = Utc::now();
        let after = (now - TimeDelta::days(30)).to_rfc3339();
        let before = (now + TimeDelta::days(90)).to_rfc3339();
        let mut rows = Vec::new();
        let mut fetched = 0;
        let mut next = None::<String>;
        for _ in 0..8 {
            let mut request = self.http.get(CALENDAR_API).bearer_auth(access).query(&[
                ("singleEvents", "true"),
                ("showDeleted", "true"),
                ("maxResults", "250"),
                ("timeMin", after.as_str()),
                ("timeMax", before.as_str()),
            ]);
            if let Some(token) = &next {
                request = request.query(&[("pageToken", token)]);
            }
            let page: Value = get_json(request).await?;
            let items = page["items"].as_array().ok_or(ProviderError::Response)?;
            let zone = page["timeZone"]
                .as_str()
                .and_then(|tz| tz.parse::<Tz>().ok());
            fetched += items.len();
            rows.extend(items.iter().filter_map(|event| calendar_row(event, zone)));
            next = page["nextPageToken"].as_str().map(str::to_owned);
            if next.is_none() {
                return Ok((fetched, rows));
            }
        }
        Err(ProviderError::Response)
    }
}

fn timestamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Micros, true)
}

fn gmail_row(id: &str, message: &Value) -> Option<(String, Data)> {
    if message["id"].as_str()? != id {
        return None;
    }
    let received =
        DateTime::from_timestamp_millis(message["internalDate"].as_str()?.parse().ok()?)?;
    let header = |name: &str| {
        message
            .pointer("/payload/headers")?
            .as_array()?
            .iter()
            .find(|value| {
                value["name"]
                    .as_str()
                    .is_some_and(|value| value.eq_ignore_ascii_case(name))
            })?["value"]
            .as_str()
    };
    let labels: Vec<_> = message["labelIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .take(1024)
        .collect();
    Some((
        id.to_owned(),
        json!({
            "message_id": id, "thread_id": message["threadId"].as_str(),
            "title": header("Subject").filter(|value| !value.is_empty()).unwrap_or("(No subject)"),
            "sender": header("From"), "received_at": timestamp(received), "labels": labels,
        })
        .as_object()?
        .clone(),
    ))
}

fn calendar_row(event: &Value, zone: Option<Tz>) -> Option<(String, Data)> {
    let id = event["id"].as_str().filter(|id| provider_id(id))?;
    let status = event["status"].as_str().unwrap_or("confirmed");
    let date = |part: &Value| {
        part["date"]
            .as_str()
            .and_then(|value| value.parse::<NaiveDate>().ok())
    };
    let instant = |part: &Value| {
        part["dateTime"]
            .as_str()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .map(|value| timestamp(value.with_timezone(&Utc)))
            .or_else(|| {
                date(part)?
                    .and_hms_opt(0, 0, 0)?
                    .and_local_timezone(zone?)
                    .earliest()
                    .map(|value| timestamp(value.with_timezone(&Utc)))
            })
    };
    let start = &event["start"];
    let end = &event["end"];
    let all_day = date(start).is_some();
    if status != "cancelled" && !all_day && instant(start).is_none() {
        return None;
    }
    Some((id.to_owned(), json!({
        "event_id": id, "title": event["summary"].as_str().filter(|value| !value.is_empty())
            .unwrap_or(if status == "cancelled" { "Cancelled event" } else { "Calendar event" }),
        "start_at": instant(start), "end_at": instant(end), "start_date": date(start),
        "end_date": date(end), "all_day": all_day, "status": status, "location": event["location"].as_str(),
    }).as_object()?.clone()))
}
