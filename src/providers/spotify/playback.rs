use chrono::{DateTime, Timelike, Utc};
use serde_json::{Value, json};

use super::provider_id;
use crate::{Data, Resource};

pub(super) fn playback(
    resource: &Resource,
    account_id: &str,
    item: &Value,
    played: DateTime<Utc>,
) -> Option<(String, Data)> {
    let track = item.get("track")?;
    let id = track
        .pointer("/linked_from/id")
        .and_then(Value::as_str)
        .or_else(|| track["id"].as_str())
        .filter(|id| provider_id(id))?;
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
