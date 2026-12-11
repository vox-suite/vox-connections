use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use url::Url;

use super::{ProviderError, Result, SyncReport, field, store_snapshot};
use crate::{Data, FieldType, Manifest, Storage};

pub const MODULE: &str = "youtube";
pub const WATCH_HISTORY: &str = "watch_history";

mod functions;
pub use functions::*;

pub fn module_spec() -> crate::ModuleSpec {
    let mut spec = crate::ModuleSpec::connector(
        manifest(),
        "YouTube",
        "Watch history",
        crate::Setup::import(
            ".json,application/json",
            "Google Takeout watch-history.json",
        ),
        Some((
            WATCH_HISTORY,
            crate::ActivityFields {
                title: "title",
                timestamp: "watched_at",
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
        WATCH_HISTORY,
        [
            ("video_id", field(Text, true, None)),
            ("title", field(Text, true, None)),
            (
                "watched_at",
                field(Instant, true, Some("provider_watched_at")),
            ),
            ("youtube_url", field(Url, true, None)),
        ],
    )
}

pub async fn import(storage: &dyn Storage, bytes: &[u8]) -> Result<SyncReport> {
    let history: Vec<Value> =
        serde_json::from_slice(bytes).map_err(|_| ProviderError::Authorization)?;
    let resource = &manifest().resources[0];
    let now = Utc::now();
    let mut report = SyncReport {
        fetched: history.len(),
        ..Default::default()
    };
    let mut rows = BTreeMap::new();
    for entry in history {
        let Some((key, data)) = watch(&entry, now) else {
            report.skipped += 1;
            continue;
        };
        if let std::collections::btree_map::Entry::Vacant(entry) = rows.entry(key) {
            entry.insert(resource.normalize(data)?);
        } else {
            report.skipped += 1;
        }
    }
    if report.fetched > 0 && rows.is_empty() {
        return Err(ProviderError::Authorization);
    }
    let fence = storage.begin_sync().await?;
    store_snapshot(storage, resource, fence, rows.into_iter().collect(), report).await
}

fn watch(entry: &Value, now: DateTime<Utc>) -> Option<(String, Data)> {
    let is_youtube = entry["products"]
        .as_array()?
        .iter()
        .any(|product| product.as_str() == Some("YouTube"));
    if !is_youtube {
        return None;
    }
    let url = Url::parse(entry["titleUrl"].as_str()?).ok()?;
    if url.scheme() != "https"
        || !matches!(
            url.host_str(),
            Some("youtube.com" | "www.youtube.com" | "m.youtube.com")
        )
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return None;
    }
    let video = match url.path() {
        "/watch" => url
            .query_pairs()
            .find(|(key, _)| key == "v")?
            .1
            .into_owned(),
        path => path.strip_prefix("/shorts/")?.to_owned(),
    };
    if video.len() != 11
        || !video
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    {
        return None;
    }
    let title = entry["title"].as_str()?.trim();
    let title = title
        .strip_prefix("Watched ")
        .or_else(|| {
            entry["activityControls"]
                .as_array()?
                .iter()
                .any(|entry| entry.as_str() == Some("YouTube watch history"))
                .then_some(title)
        })?
        .trim();
    if title.is_empty() || title.len() > 2000 || title.contains('\0') {
        return None;
    }
    let time = DateTime::parse_from_rfc3339(entry["time"].as_str()?)
        .ok()?
        .with_timezone(&Utc);
    if time > now {
        return None;
    }
    let timestamp = FieldType::Instant
        .normalize(&json!(time))?
        .as_str()?
        .to_owned();
    let key = format!("{video}:{timestamp}");
    let data = json!({
        "video_id": video,
        "title": title,
        "watched_at": timestamp,
        "youtube_url": format!("https://www.youtube.com/watch?v={video}"),
    });
    Some((key, serde_json::from_value(data).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_keys_ignore_url_variations_and_timezone_offsets() {
        let now = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let first = json!({
            "products": ["YouTube"],
            "title": "Watched A video",
            "titleUrl": "https://www.youtube.com/watch?v=abcdefghijk&t=36s",
            "time": "2026-01-01T10:00:00Z",
        });
        let mut second = first.clone();
        second["titleUrl"] = json!("https://m.youtube.com/shorts/abcdefghijk");
        second["time"] = json!("2026-01-01T15:30:00+05:30");
        let record = watch(&first, now).unwrap();
        assert_eq!(record, watch(&second, now).unwrap());
        assert_eq!(record.1["title"], "A video");
        assert_eq!(
            record.1["youtube_url"],
            "https://www.youtube.com/watch?v=abcdefghijk"
        );
        second["titleUrl"] = json!("https://www.youtube.com@bad.example/watch?v=abcdefghijk");
        assert!(watch(&second, now).is_none());
        second["titleUrl"] = json!("https://www.youtube.com/results?search_query=video");
        assert!(watch(&second, now).is_none());
    }
}
