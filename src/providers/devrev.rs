use chrono::{DateTime, SecondsFormat, Utc};
use reqwest::Client as HttpClient;
use serde_json::{Value, json};

use super::{
    Account, LinkedAccount, ProviderError, Result, SyncReport, Tokens, field, get_json,
    http_client, store_snapshot,
};
use crate::{Data, FieldType, Manifest, Storage};

pub const MODULE: &str = "devrev";
pub const WORK: &str = "assigned_work";
const API: &str = "https://api.devrev.ai";

pub fn module_spec() -> crate::ModuleSpec {
    crate::ModuleSpec::connector(
        manifest(),
        "DevRev",
        "Assigned work",
        crate::Setup::credential("pat", "DevRev personal access token"),
        Some((
            WORK,
            crate::ActivityFields {
                title: "title",
                timestamp: "modified_at",
            },
        )),
    )
}

pub fn manifest() -> Manifest {
    use FieldType::*;
    super::manifest(
        MODULE,
        WORK,
        [
            ("work_id", field(Text, true, None)),
            ("title", field(Text, true, Some("display_id"))),
            ("kind", field(Text, true, None)),
            ("work_created_at", field(Instant, true, None)),
            ("modified_at", field(Instant, true, None)),
        ],
    )
}

pub struct Client(HttpClient);

impl Client {
    pub fn new() -> Result<Self> {
        Ok(Self(http_client()?))
    }

    pub async fn link(&self, pat: &str) -> Result<LinkedAccount> {
        let pat = pat.trim();
        if pat.is_empty() || pat.len() > 8192 || pat.bytes().any(|b| !b.is_ascii_graphic()) {
            return Err(ProviderError::Authorization);
        }
        Ok(LinkedAccount {
            account: self.account(pat).await?,
            tokens: Tokens {
                access_token: pat.to_owned(),
                refresh_token: String::new(),
                expires_in: 0,
                refresh_expires_in: None,
            },
        })
    }

    async fn account(&self, pat: &str) -> Result<Account> {
        let value: Value =
            get_json(self.0.get(format!("{API}/dev-users.self")).bearer_auth(pat)).await?;
        let user = &value["dev_user"];
        let id = user["id"]
            .as_str()
            .filter(|id| id.starts_with("don:") && id.contains(":devu/") && id.len() < 256)
            .ok_or(ProviderError::Response)?;
        Ok(Account {
            id: id.to_owned(),
            display_name: user["display_name"].as_str().map(str::to_owned),
        })
    }

    pub async fn sync(
        &self,
        storage: &dyn Storage,
        account: &str,
        pat: &str,
    ) -> Result<SyncReport> {
        let fence = storage.begin_sync().await?;
        if self.account(pat).await?.id != account {
            return Err(ProviderError::AccountMismatch);
        }
        let mut fetched = 0;
        let mut rows = Vec::new();
        let mut cursor = None::<String>;
        for _ in 0..5 {
            let mut filters = json!({"owned_by": [account], "limit": 50});
            if let Some(cursor) = &cursor {
                filters["cursor"] = json!(cursor);
            }
            let page: Value = get_json(
                self.0
                    .post(format!("{API}/works.list"))
                    .bearer_auth(pat)
                    .header("Content-Type", "application/json")
                    .body(filters.to_string()),
            )
            .await?;
            let works = page["works"]
                .as_array()
                .filter(|works| works.len() <= 50)
                .ok_or(ProviderError::Response)?;
            fetched += works.len();
            rows.extend(works.iter().filter_map(|work| work_row(account, work)));
            cursor = page["next_cursor"]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        let report = SyncReport {
            fetched,
            changed: 0,
            skipped: fetched - rows.len(),
        };
        store_snapshot(storage, &manifest().resources[0], fence, rows, report).await
    }
}

fn work_row(account: &str, work: &Value) -> Option<(String, Data)> {
    if !work["owned_by"]
        .as_array()?
        .iter()
        .any(|owner| owner["id"].as_str() == Some(account))
    {
        return None;
    }
    let id = work["id"]
        .as_str()
        .filter(|id| id.starts_with("don:") && id.len() <= 512)?;
    let display_id = work["display_id"].as_str().filter(|id| !id.is_empty())?;
    let date = |field: &str| {
        let time = DateTime::parse_from_rfc3339(work[field].as_str()?).ok()?;
        Some(
            time.with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::Micros, true),
        )
    };
    Some((
        id.to_owned(),
        json!({
            "work_id": id,
            "title": display_id,
            "kind": work["type"].as_str().unwrap_or("work"),
            "work_created_at": date("created_date")?,
            "modified_at": date("modified_date")?,
        })
        .as_object()?
        .clone(),
    ))
}
