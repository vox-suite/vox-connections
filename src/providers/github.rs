use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, Utc};
use reqwest::{Client as HttpClient, StatusCode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::{
    Account, LinkedAccount, ProviderError, Result, SyncReport, Tokens, checked, decode_json, field,
    http_client, provider_id, store_snapshot,
};
use crate::{Data, FieldType, Manifest, Resource, Storage};

pub const MODULE: &str = "github";
pub const ACTIVITY: &str = "activity";
const API: &str = "https://api.github.com";
const PAGE_SIZE: usize = 100;

mod functions;
pub use functions::*;

pub fn module_spec() -> crate::ModuleSpec {
    let mut spec = crate::ModuleSpec::connector(
        manifest(),
        "GitHub",
        "Your merged and closed pull requests",
        crate::Setup {
            addons: &["repositories"],
            help: Some(
                "Use a classic PAT with repo access for private repositories and authorize your organization’s SSO if required. Fine-grained read-only tokens also work.",
            ),
            ..crate::Setup::credential("pat", "GitHub personal access token")
        },
        Some((
            ACTIVITY,
            crate::ActivityFields {
                title: "title",
                timestamp: "occurred_at",
            },
        )),
    );
    spec.exports[0].fields.extend([
        "repository",
        "url",
        "additions",
        "deletions",
        "comment_count",
        "commit_sha",
        "pr_number",
        "pr_state",
    ]);
    spec.functions = functions::FUNCTIONS;
    spec
}

pub fn manifest() -> Manifest {
    use FieldType::*;
    let mut manifest = super::manifest(
        MODULE,
        ACTIVITY,
        [
            ("title", field(Text, true, None)),
            ("occurred_at", field(Instant, true, None)),
            ("kind", field(Text, true, None)),
            ("repository", field(Text, true, None)),
            ("url", field(Url, true, None)),
            ("additions", field(Integer, true, None)),
            ("deletions", field(Integer, true, None)),
            ("comment_count", field(Integer, false, None)),
            ("commit_sha", field(Text, false, None)),
            ("pr_number", field(Integer, false, None)),
            ("pr_state", field(Text, false, None)),
            ("merged_at", field(Instant, false, None)),
            ("source_updated_at", field(Instant, false, None)),
        ],
    );
    manifest.resources[0].version = 2;
    manifest
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Repository {
    pub id: u64,
    pub full_name: String,
    pub private: bool,
}

#[derive(Deserialize)]
struct Actor {
    id: u64,
    login: String,
}

pub struct Client {
    http: HttpClient,
    api: String,
}

impl Client {
    pub fn new() -> Result<Self> {
        Ok(Self {
            http: http_client()?,
            api: API.into(),
        })
    }

    pub async fn link(&self, pat: &str) -> Result<LinkedAccount> {
        let pat = pat.trim();
        pat.strip_prefix("ghp_")
            .or_else(|| pat.strip_prefix("github_pat_"))
            .filter(|suffix| {
                !suffix.is_empty()
                    && suffix.len() <= 512
                    && suffix
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
            .ok_or(ProviderError::Authorization)?;
        let actor = self.actor(pat).await?;
        Ok(LinkedAccount {
            account: Account {
                id: actor.id.to_string(),
                display_name: Some(actor.login),
            },
            tokens: Tokens {
                access_token: pat.to_owned(),
                refresh_token: String::new(),
                expires_in: 0,
                refresh_expires_in: None,
            },
        })
    }

    pub async fn repositories(&self, pat: &str) -> Result<Vec<Repository>> {
        let repos = self
            .collect::<Repository>(pat, "user/repos", &[("sort", "full_name")])
            .await?;
        if repos
            .iter()
            .any(|repo| repo.id == 0 || !valid_repo(&repo.full_name))
        {
            return Err(ProviderError::Response);
        }
        Ok(repos)
    }

    pub async fn sync(
        &self,
        storage: &dyn Storage,
        account_id: &str,
        token: &str,
        selection: RepositorySelection<'_>,
        checkpoints: &dyn super::SyncCheckpoints,
    ) -> Result<RepositorySync> {
        let RepositorySelection {
            repositories: repos,
            since,
        } = selection;
        let mut expected = checkpoints.load().await?;
        let mut progress = RepositorySync::resume(expected.as_ref())?;
        let actor = self.actor(token).await?;
        if actor.id.to_string() != account_id {
            return Err(ProviderError::AccountMismatch);
        }
        if repos.is_empty() {
            return Ok(progress);
        }
        let available = self.repositories(token).await?;
        let repos: Vec<_> = repos
            .iter()
            .map(|name| {
                available
                    .iter()
                    .find(|repo| repo.full_name.eq_ignore_ascii_case(name))
                    .ok_or(ProviderError::ReconnectRequired)
            })
            .collect::<Result<_>>()?;

        let resource = manifest().resources.remove(0);
        let mut run = SyncRun {
            client: self,
            token,
            actor,
            since,
            storage,
            resource,
            fence: storage.begin_sync().await?,
            report: std::mem::take(&mut progress.report),
        };
        // Reuse details already written by an interrupted backfill.
        let mut stored = if since.is_none()
            && repos
                .iter()
                .any(|repo| !progress.completed.contains(&repo.id))
        {
            stored_repositories(storage).await?
        } else {
            HashMap::new()
        };
        for repo in repos {
            if progress.completed.contains(&repo.id) {
                continue;
            }
            let known = stored.remove(&repo.full_name).unwrap_or_default();
            run.sync_pulls(repo, &known).await?;
            progress.completed.insert(repo.id);
            progress.report = run.report.clone();
            let next = serde_json::to_value(&progress).map_err(|_| ProviderError::Response)?;
            checkpoints.save(expected.as_ref(), Some(&next)).await?;
            expected = Some(next);
        }
        Ok(progress)
    }

    async fn actor(&self, pat: &str) -> Result<Actor> {
        let actor: Actor = self.get(pat, "user", &[]).await?;
        if actor.id == 0 || !provider_id(&actor.login) {
            return Err(ProviderError::Response);
        }
        Ok(actor)
    }

    async fn get<T: DeserializeOwned>(
        &self,
        token: &str,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T> {
        let response = self
            .http
            .get(format!("{}/{path}", self.api))
            .query(query)
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "Vox")
            .header("X-GitHub-Api-Version", "2026-03-10")
            .send()
            .await
            .map_err(|_| ProviderError::Request)?;
        // GitHub returns 403 for rate limits as well as access denials.
        if matches!(
            response.status(),
            StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
        ) {
            let header = |name: &str| {
                response
                    .headers()
                    .get(name)?
                    .to_str()
                    .ok()?
                    .parse::<u64>()
                    .ok()
            };
            if let Some(retry) = header("retry-after") {
                return Err(ProviderError::RateLimited(retry.clamp(1, 86_400)));
            }
            if header("x-ratelimit-remaining") == Some(0) {
                let now = Utc::now().timestamp().unsigned_abs();
                let retry =
                    header("x-ratelimit-reset").map_or(60, |reset| reset.saturating_sub(now));
                return Err(ProviderError::RateLimited(retry.clamp(1, 86_400)));
            }
        }
        decode_json(checked(response)?).await
    }

    async fn page<T: DeserializeOwned>(
        &self,
        token: &str,
        path: &str,
        query: &[(&str, &str)],
        page: usize,
    ) -> Result<Vec<T>> {
        let page = page.to_string();
        let limit = PAGE_SIZE.to_string();
        let mut query = query.to_vec();
        query.extend([("page", page.as_str()), ("per_page", limit.as_str())]);
        self.get(token, path, &query).await
    }

    async fn collect<T: DeserializeOwned>(
        &self,
        token: &str,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Vec<T>> {
        let mut rows = Vec::new();
        for page in 1.. {
            let batch = self.page::<T>(token, path, query, page).await?;
            let done = batch.len() < PAGE_SIZE;
            rows.extend(batch);
            if done {
                break;
            }
        }
        Ok(rows)
    }
}

/// Progress from one sweep of the selected repositories.
#[derive(Serialize, Deserialize)]
pub struct RepositorySync {
    pub started_at: DateTime<Utc>,
    completed: BTreeSet<u64>,
    pub report: SyncReport,
}

impl RepositorySync {
    fn resume(saved: Option<&Value>) -> Result<Self> {
        match saved {
            // Restart an unfinished sweep from the full-activity connector.
            // Core retains the previous successful watermark until this sweep completes.
            Some(value) if value.get("heads").is_none() => {
                serde_json::from_value(value.clone()).map_err(|_| ProviderError::Response)
            }
            _ => Ok(Self {
                started_at: Utc::now(),
                completed: BTreeSet::new(),
                report: SyncReport::default(),
            }),
        }
    }
}

struct SyncRun<'a> {
    client: &'a Client,
    token: &'a str,
    actor: Actor,
    since: Option<DateTime<Utc>>,
    storage: &'a dyn Storage,
    resource: Resource,
    fence: i64,
    report: SyncReport,
}

async fn stored_repositories(
    storage: &dyn Storage,
) -> Result<HashMap<String, HashMap<u64, DateTime<Utc>>>> {
    let mut known = HashMap::<String, HashMap<u64, DateTime<Utc>>>::new();
    let mut cursor = None;
    loop {
        let page = storage.list(ACTIVITY, cursor.as_deref(), 100).await?;
        for record in page.records {
            let data = record.data;
            if !matches!(
                data.get("pr_state").and_then(Value::as_str),
                Some("merged" | "closed")
            ) {
                continue;
            }
            if let Some(((repo, number), updated)) = data
                .get("repository")
                .and_then(Value::as_str)
                .zip(
                    data.get("pr_number")
                        .and_then(Value::as_str)
                        .and_then(|number| number.parse().ok()),
                )
                .zip(data.get("source_updated_at").and_then(date))
            {
                known
                    .entry(repo.to_owned())
                    .or_default()
                    .insert(number, updated);
            }
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Ok(known);
        }
    }
}

impl SyncRun<'_> {
    async fn sync_pulls(
        &mut self,
        repo: &Repository,
        known: &HashMap<u64, DateTime<Utc>>,
    ) -> Result<()> {
        let path = format!("repos/{}/pulls", repo.full_name);
        let (sort, direction) = if self.since.is_some() {
            ("updated", "desc")
        } else {
            ("created", "asc")
        };
        let query = [
            ("state", "closed"),
            ("sort", sort),
            ("direction", direction),
        ];
        for page in 1.. {
            let pulls: Vec<Value> = self.client.page(self.token, &path, &query, page).await?;
            let mut done = pulls.len() < PAGE_SIZE;
            let mut rows = Vec::new();
            for pull in pulls {
                let updated = date(&pull["updated_at"]).ok_or(ProviderError::Response)?;
                if self.since.is_some_and(|since| updated < since) {
                    done = true;
                    break;
                }
                if pull["state"].as_str() != Some("closed")
                    || pull["user"]["id"].as_u64() != Some(self.actor.id)
                {
                    continue;
                }
                let number = pull["number"]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .ok_or(ProviderError::Response)?;
                if known.get(&number) == Some(&updated) {
                    continue;
                }
                let detail: Value = self
                    .client
                    .get(self.token, &format!("{path}/{number}"), &[])
                    .await?;
                self.push(&mut rows, pull_row(repo, &detail, self.actor.id));
            }
            self.write(rows).await?;
            if done {
                break;
            }
        }
        Ok(())
    }

    fn push(&mut self, rows: &mut Vec<(String, Data)>, row: Option<(String, Data)>) {
        self.report.fetched += 1;
        match row {
            Some(row) => rows.push(row),
            None => self.report.skipped += 1,
        }
    }

    async fn write(&mut self, rows: Vec<(String, Data)>) -> Result<()> {
        self.report = store_snapshot(
            self.storage,
            &self.resource,
            self.fence,
            rows,
            std::mem::take(&mut self.report),
        )
        .await?;
        Ok(())
    }
}

fn valid_repo(full_name: &str) -> bool {
    let Some((owner, repo)) = full_name.split_once('/') else {
        return false;
    };
    [owner, repo]
        .into_iter()
        .all(|part| provider_id(part) && !matches!(part, "." | ".."))
}

fn date(value: &Value) -> Option<DateTime<Utc>> {
    Some(DateTime::parse_from_rfc3339(value.as_str()?).ok()?.to_utc())
}

fn count(value: &Value) -> Option<String> {
    Some(value.as_i64().filter(|count| *count >= 0)?.to_string())
}

fn pull_row(repo: &Repository, pull: &Value, actor_id: u64) -> Option<(String, Data)> {
    if pull["state"].as_str() != Some("closed") || pull["user"]["id"].as_u64() != Some(actor_id) {
        return None;
    }
    let number = count(&pull["number"])?;
    let merged_at = date(&pull["merged_at"]);
    let state = if merged_at.is_some() {
        "merged"
    } else {
        "closed"
    };
    let data = json!({
        "title": pull["title"].as_str()?.replace('\0', ""),
        "occurred_at": merged_at.or_else(|| date(&pull["closed_at"]))?,
        "kind": "pull_request",
        "repository": repo.full_name,
        "url": format!("https://github.com/{}/pull/{number}", repo.full_name),
        "additions": count(&pull["additions"])?,
        "deletions": count(&pull["deletions"])?,
        "comment_count": count(&pull["comments"]),
        "pr_number": number,
        "pr_state": state,
        "merged_at": merged_at,
        "source_updated_at": date(&pull["updated_at"])
    });
    Some((
        format!("{}/pr/{number}", repo.id),
        data.as_object()?.clone(),
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn retry_skips_completed_repositories_and_keeps_the_original_watermark() {
        use crate::providers::SyncCheckpoints;
        use crate::providers::pagination::test_support::{Server, Store};

        let mut first_attempt = true;
        let mut first_repo_requests = 0;
        let pull = json!({
            "number": 1, "title": "First PR", "user": {"id": 9},
            "closed_at": "2026-12-02T08:30:00Z", "updated_at": "2026-12-02T08:30:00Z",
            "state": "closed", "additions": 3, "deletions": 1
        });
        let open = json!({"number": 2, "user": {"id": 9}, "state": "open", "updated_at": "2026-12-02T08:30:00Z"});
        let other_author = json!({"number": 3, "user": {"id": 8}, "state": "closed", "updated_at": "2026-12-02T08:30:00Z"});
        let server = Server::start(move |url| {
            if url.path().ends_with("/pulls") {
                assert_eq!(
                    url.query_pairs()
                        .find(|(name, _)| name == "state")
                        .unwrap()
                        .1,
                    "closed"
                );
            }
            match url.path() {
                "/user" => (200, json!({"id": 9, "login": "author"})),
                "/user/repos" => (
                    200,
                    json!([
                        {"id": 1, "full_name": "owner/first", "private": false},
                        {"id": 2, "full_name": "owner/second", "private": false}
                    ]),
                ),
                "/repos/owner/first/pulls" => {
                    first_repo_requests += 1;
                    assert_eq!(first_repo_requests, 1);
                    (200, json!([pull, open, other_author]))
                }
                "/repos/owner/first/pulls/1" => (200, pull.clone()),
                "/repos/owner/second/pulls" if first_attempt => {
                    first_attempt = false;
                    (502, json!({}))
                }
                "/repos/owner/second/pulls" => (200, json!([])),
                path => panic!("Unexpected request {path}"),
            }
        });
        let client = Client {
            http: http_client().unwrap(),
            api: server.url.clone(),
        };
        let store = Store::default();
        store
            .save(None, Some(&json!({"heads": {"owner/first": {}}})))
            .await
            .unwrap();
        let repositories = ["owner/first".into(), "owner/second".into()];
        let selection = || RepositorySelection {
            repositories: &repositories,
            since: Some("2026-12-01T00:00:00Z".parse().unwrap()),
        };

        assert!(
            client
                .sync(&store, "9", "token", selection(), &store)
                .await
                .is_err()
        );
        let prior = RepositorySync::resume(store.load().await.unwrap().as_ref()).unwrap();
        assert!(prior.completed.contains(&1));
        assert!(!prior.completed.contains(&2));
        assert_eq!(prior.report.changed, 1);
        let resumed = client
            .sync(&store, "9", "token", selection(), &store)
            .await
            .unwrap();
        assert_eq!(resumed.completed.len(), 2);
        assert_eq!(resumed.started_at, prior.started_at);
        assert_eq!(resumed.report, prior.report);
    }

    #[test]
    fn records_merged_and_closed_outcomes_for_the_linked_author() {
        let repo = Repository {
            id: 4,
            full_name: "vox-suite/vox-core".into(),
            private: true,
        };
        let mut pr = json!({
            "number": 12, "title": "Connect GitHub",
            "user": {"id": 9}, "closed_at": "2026-12-02T08:30:00Z",
            "state": "closed", "merged_at": "2026-12-02T08:29:00Z",
            "additions": 21, "deletions": 6, "body": "private PR body"
        });
        let schema = manifest().resources.remove(0);
        assert!(pull_row(&repo, &pr, 88).is_none());
        let (key, merged) = pull_row(&repo, &pr, 9).unwrap();
        assert_eq!(key, "4/pr/12");
        let merged = schema.normalize(merged).unwrap();
        assert_eq!(merged["pr_state"], "merged");
        assert_eq!(
            date(&merged["occurred_at"]),
            "2026-12-02T08:29:00Z".parse().ok()
        );
        assert!(!merged.contains_key("body"));

        pr["merged_at"] = Value::Null;
        let (closed_key, closed) = pull_row(&repo, &pr, 9).unwrap();
        assert_eq!(closed_key, key);
        assert_eq!(closed["pr_state"], "closed");
        assert_eq!(
            date(&closed["occurred_at"]),
            "2026-12-02T08:30:00Z".parse().ok()
        );

        pr["state"] = json!("open");
        assert!(pull_row(&repo, &pr, 9).is_none());
    }

    #[test]
    fn repository_names_cannot_change_the_request_path() {
        assert!(valid_repo("vox-suite/vox-core"));
        for value in ["vox-suite/..", "vox-suite/a?per_page=100", "a/b/c", "a/%2f"] {
            assert!(!valid_repo(value));
        }
    }
}
