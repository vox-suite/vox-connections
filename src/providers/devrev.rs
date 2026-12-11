use chrono::{DateTime, Months, SecondsFormat, Utc};
use reqwest::Client as HttpClient;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

use super::{
    Account, LinkedAccount, ProviderError, Result, SyncReport, Tokens, field, get_json,
    http_client, store_snapshot,
};
use crate::{Data, FieldType, Manifest, Storage};

pub const MODULE: &str = "devrev";
pub const WORK: &str = "assigned_work";
const API: &str = "https://api.devrev.ai";

mod functions;
pub use functions::*;

pub fn module_spec() -> crate::ModuleSpec {
    let mut spec = crate::ModuleSpec::connector(
        manifest(),
        "DevRev",
        "Issues you created and own",
        crate::Setup::credential("pat", "DevRev personal access token"),
        Some((
            WORK,
            crate::ActivityFields {
                title: "title",
                timestamp: "work_created_at",
            },
        )),
    );
    spec.exports[0].fields.extend(["display_id", "description"]);
    spec.functions = functions::FUNCTIONS;
    spec
}

pub fn manifest() -> Manifest {
    use FieldType::*;
    let mut manifest = super::manifest(
        MODULE,
        WORK,
        [
            ("work_id", field(Text, true, None)),
            ("title", field(Text, true, Some("display_id"))),
            ("display_id", field(Text, false, None)),
            ("description", field(Text, false, None)),
            ("kind", field(Text, true, None)),
            ("work_created_at", field(Instant, true, None)),
            ("modified_at", field(Instant, true, None)),
        ],
    );
    manifest.resources[0].version = 2;
    manifest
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
        let cutoff = Utc::now()
            .checked_sub_months(Months::new(12))
            .ok_or(ProviderError::Response)?;
        let resource = manifest().resources.remove(0);
        let mut stored = stored_issues(storage).await?;
        let mut report = SyncReport::default();
        let mut cursor = None::<String>;
        let mut seen = HashSet::new();
        loop {
            let mut filters = json!({
                "type": ["issue"], "created_by": [account], "owned_by": [account],
                "limit": 50,
            });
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
            let mut rows: Vec<_> = works
                .iter()
                .filter_map(|work| work_row(account, cutoff, work))
                .collect();
            report.fetched += works.len();
            report.skipped += works.len() - rows.len();
            rows.retain(|(id, data)| stored.remove(id).as_ref() != Some(data));
            report = store_snapshot(storage, &resource, fence, rows, report).await?;
            let Some(next) = page["next_cursor"]
                .as_str()
                .filter(|cursor| !cursor.is_empty())
            else {
                return Ok(report);
            };
            if !seen.insert(next.to_owned()) {
                return Err(ProviderError::Response);
            }
            cursor = Some(next.to_owned());
        }
    }
}

async fn stored_issues(storage: &dyn Storage) -> Result<HashMap<String, Data>> {
    let mut known = HashMap::new();
    let mut cursor = None;
    loop {
        let page = storage.list(WORK, cursor.as_deref(), 100).await?;
        for record in page.records {
            if let Some(id) = record.data["work_id"].as_str() {
                known.insert(id.to_owned(), record.data);
            }
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(known);
        }
    }
}

fn work_row(account: &str, cutoff: DateTime<Utc>, work: &Value) -> Option<(String, Data)> {
    if work["type"] != "issue"
        || work["created_by"]["id"].as_str() != Some(account)
        || !work["owned_by"]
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
    let created = DateTime::parse_from_rfc3339(work["created_date"].as_str()?)
        .ok()?
        .with_timezone(&Utc);
    if created < cutoff {
        return None;
    }
    let title = work["title"].as_str()?.trim().replace('\0', "");
    let title: String = title.chars().take(500).collect();
    let description = work["body"].as_str().map(|text| text.replace('\0', ""));
    let date = |field: &str| {
        let time = DateTime::parse_from_rfc3339(work[field].as_str()?).ok()?;
        Some(
            DateTime::<Utc>::from_timestamp_micros(time.timestamp_micros())?
                .to_rfc3339_opts(SecondsFormat::AutoSi, true),
        )
    };
    Some((
        id.to_owned(),
        json!({
            "work_id": id,
            "title": if title.is_empty() { display_id } else { &title },
            "display_id": display_id,
            "description": description,
            "kind": "issue",
            "work_created_at": date("created_date")?,
            "modified_at": date("modified_date")?,
        })
        .as_object()?
        .clone(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exports_recent_issues_created_and_owned_by_the_account() {
        let user = "don:identity:devu/test";
        let cutoff = "2025-12-08T00:00:00Z".parse().unwrap();
        let mut issue = json!({
            "type": "issue", "id": "don:core:issue/test", "display_id": "ISS-12",
            "title": "Review connector history", "body": "Description",
            "created_by": {"id":user}, "owned_by": [{"id":user}],
            "created_date": "2026-01-02T00:00:00Z", "modified_date": "2026-01-03T00:00:00Z",
        });
        let (_, row) = work_row(user, cutoff, &issue).unwrap();
        let exported = module_spec().exports[0].project(&row).unwrap();
        assert_eq!(exported["title"], "Review connector history");
        assert_eq!(exported["description"], "Description");
        assert_eq!(exported["occurred_at"], "2026-01-02T00:00:00Z");
        issue["owned_by"] = json!([{"id":"someone-else"}]);
        assert!(work_row(user, cutoff, &issue).is_none());
    }
}
