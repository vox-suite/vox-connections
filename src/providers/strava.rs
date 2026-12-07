use std::collections::HashSet;

use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use csv::{ReaderBuilder, StringRecord, Trim};
use serde_json::{Value, json};

use super::{ProviderError, Result, SyncReport, field, store_snapshot};
use crate::{Data, FieldType, Manifest, Resource, Storage};

pub const MODULE: &str = "strava";
pub const ACTIVITIES: &str = "activities";

pub fn module_spec() -> crate::ModuleSpec {
    crate::ModuleSpec::connector(
        manifest(),
        "Strava",
        "Workouts",
        crate::Setup::import(".csv,text/csv", "Strava activities CSV"),
        Some((
            ACTIVITIES,
            crate::ActivityFields {
                title: "title",
                timestamp: "started_at",
            },
        )),
    )
}

pub fn manifest() -> Manifest {
    use FieldType::*;
    super::manifest(
        MODULE,
        ACTIVITIES,
        [
            ("activity_id", field(Text, true, None)),
            ("title", field(Text, true, None)),
            ("started_at", field(Instant, true, Some("occurred_at"))),
            ("kind", field(Text, true, None)),
            ("distance_m", field(Float, false, None)),
            ("moving_time_s", field(Integer, false, None)),
            ("elapsed_time_s", field(Integer, false, None)),
            ("strava_url", field(Url, true, None)),
        ],
    )
}

/// Ingest the athlete's own `activities.csv` from Strava's account download.
pub async fn import(storage: &dyn Storage, bytes: &[u8]) -> Result<SyncReport> {
    let manifest = manifest();
    let resource = &manifest.resources[0];
    let (rows, report) = parse_archive(bytes, resource)?;
    let fence = storage.begin_sync().await?;
    store_snapshot(storage, resource, fence, rows, report).await
}

fn parse_archive(bytes: &[u8], resource: &Resource) -> Result<(Vec<(String, Data)>, SyncReport)> {
    const MAX_ARCHIVE_BYTES: usize = 16 * 1024 * 1024;
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err(ProviderError::Response);
    }
    let mut reader = ReaderBuilder::new().trim(Trim::All).from_reader(bytes);
    let header = reader.headers().map_err(|_| ProviderError::Response)?;
    let column = |name| header.iter().position(|field| field == name);
    let required = |name| column(name).ok_or(ProviderError::Response);
    let id = required("Activity ID")?;
    let date = required("Activity Date")?;
    let name = required("Activity Name")?;
    let sport = required("Activity Type")?;
    let elapsed = column("Elapsed Time");
    let moving = column("Moving Time");
    // The first Distance is localized for display. The second is always in meters.
    let distance = header
        .iter()
        .enumerate()
        .filter(|(_, field)| *field == "Distance")
        .nth(1)
        .map(|(index, _)| index);

    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    let mut report = SyncReport::default();
    for row in reader.records() {
        let row = row.map_err(|_| ProviderError::Response)?;
        report.fetched += 1;
        let activity = || {
            let id = row.get(id)?.parse::<u64>().ok().filter(|id| *id > 0)?;
            let started = started_at(row.get(date)?)?;
            let sport = row.get(sport)?.trim();
            if sport.is_empty() {
                return None;
            }
            let title = row.get(name)?.trim();
            let distance = distance
                .and_then(|column| row.get(column))
                .and_then(|value| value.parse::<f64>().ok())
                .filter(|value| value.is_finite() && *value >= 0.0);
            let data = json!({
                "activity_id": id.to_string(),
                "title": if title.is_empty() { sport } else { title },
                "started_at": started.to_rfc3339_opts(SecondsFormat::Micros, true),
                "kind": sport,
                "distance_m": distance,
                "moving_time_s": seconds(&row, moving),
                "elapsed_time_s": seconds(&row, elapsed),
                "strava_url": format!("https://www.strava.com/activities/{id}"),
            });
            let Value::Object(data) = data else {
                unreachable!()
            };
            Some((id, resource.normalize(data).ok()?))
        };
        if let Some((id, data)) = activity()
            && seen.insert(id)
        {
            rows.push((id.to_string(), data));
        } else {
            report.skipped += 1;
        }
    }
    if report.fetched > 0 && rows.is_empty() {
        return Err(ProviderError::Response);
    }
    Ok((rows, report))
}

fn started_at(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|date| date.with_timezone(&Utc))
        .or_else(|_| {
            NaiveDateTime::parse_from_str(value, "%b %d, %Y, %I:%M:%S %p")
                .map(|date| date.and_utc())
        })
        .ok()
}

fn seconds(row: &StringRecord, column: Option<usize>) -> Option<String> {
    let value = row.get(column?)?;
    let (whole, fractional) = value.split_once('.').unwrap_or((value, ""));
    if !fractional.bytes().all(|digit| digit == b'0') {
        return None;
    }
    let seconds = whole.parse::<i64>().ok().filter(|seconds| *seconds >= 0)?;
    Some(seconds.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_metric_distance_and_preserves_csv_titles() {
        let input = b"\xef\xbb\xbfActivity ID,Activity Date,Activity Name,Activity Type,Activity Private Note,Elapsed Time,Distance,Elapsed Time,Moving Time,Distance\r\n\
            234,\"Aug 24, 2024, 10:47:26 AM\",\"Morning run, with \"\"hills\"\"\",Run,discarded,1955,4.55,1955.0,1780.0,4551.3198\r\n\
            234,\"Aug 24, 2024, 10:47:26 AM\",Repeating,Run,,1955,4.55,1955.0,1780.0,4551.3198\r\n\
            broken,\"Aug 24, 2024, 10:47:26 AM\",Broken,Run,,,,,,\r\n";
        let (rows, report) = parse_archive(input, &manifest().resources[0]).unwrap();

        assert_eq!(report.fetched, 3);
        assert_eq!(report.skipped, 2);
        assert_eq!(rows.len(), 1);
        let (key, activity) = &rows[0];
        assert_eq!(key, "234");
        assert_eq!(activity["started_at"], "2024-08-24T10:47:26Z");
        assert_eq!(activity["title"], "Morning run, with \"hills\"");
        assert_eq!(activity["distance_m"], 4551.3198);
        assert_eq!(activity["moving_time_s"], "1780");
        assert_eq!(activity["elapsed_time_s"], "1955");
        assert_eq!(
            activity["strava_url"],
            "https://www.strava.com/activities/234"
        );
        assert_eq!(activity.len(), 8);
    }

    #[test]
    fn does_not_infer_distance_units_or_accept_unrelated_csv() {
        let manifest = manifest();
        let resource = &manifest.resources[0];
        let input = b"Activity ID,Activity Date,Activity Name,Activity Type,Distance\n\
            234,2025-01-02T10:00:00+05:30,Morning walk,Walk,1.5\n";
        let (rows, _) = parse_archive(input, resource).unwrap();
        assert_eq!(rows[0].1["started_at"], "2025-01-02T04:30:00Z");
        assert!(rows[0].1["distance_m"].is_null());
        assert!(parse_archive(b"Name,ID\nWalk,1\n", resource).is_err());
        assert!(
            parse_archive(
                b"Activity ID,Activity Name,Activity Date,Activity Type\n1,Walk,invalid,Walk\n",
                resource
            )
            .is_err()
        );
    }
}
