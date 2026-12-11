use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Client, manifest, playback::playback};
use crate::providers::{ProviderError, Result, SyncReport, get_json, store_snapshot};
use crate::{Data, Resource, Storage};

const PAGE_SIZE: usize = 50;

/// Per-account state. Keep the old boundary until all pages up to it have been stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HistoryCheckpoint {
    Complete {
        through_ms: i64,
    },
    Backfill {
        through_ms: Option<i64>,
        newest_ms: i64,
        before_ms: i64,
    },
}

impl HistoryCheckpoint {
    pub fn at(played_at_ms: i64) -> Self {
        Self::Complete {
            through_ms: played_at_ms,
        }
    }

    fn through(&self) -> Option<i64> {
        match *self {
            Self::Complete { through_ms } => Some(through_ms),
            Self::Backfill { through_ms, .. } => through_ms,
        }
    }

    fn before(&self) -> Option<i64> {
        match *self {
            Self::Backfill { before_ms, .. } => Some(before_ms),
            Self::Complete { .. } => None,
        }
    }
}

/// Hosts persist this state separately from user-visible playback records.
#[async_trait::async_trait]
pub trait HistoryCheckpoints: Send + Sync {
    async fn load(&self) -> crate::Result<Option<HistoryCheckpoint>>;

    /// Compare and swap. Return StorageError::StaleSync if another sync advanced the checkpoint.
    async fn save(
        &self,
        expected: Option<&HistoryCheckpoint>,
        next: &HistoryCheckpoint,
    ) -> crate::Result<()>;
}

#[derive(Deserialize)]
struct HistoryPage {
    items: Vec<Value>,
}

#[derive(Default)]
struct PlaybackBatch {
    rows: Vec<(String, Data)>,
    skipped: usize,
    oldest_ms: Option<i64>,
    newest_ms: Option<i64>,
}

impl HistoryPage {
    fn batch(&self, resource: &Resource, account: &str, through: Option<i64>) -> PlaybackBatch {
        let mut batch = PlaybackBatch::default();
        for item in &self.items {
            let Some(played) = item["played_at"]
                .as_str()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            else {
                batch.skipped += 1;
                continue;
            };
            let millis = played.timestamp_millis();
            batch.oldest_ms = Some(batch.oldest_ms.map_or(millis, |oldest| oldest.min(millis)));
            batch.newest_ms = Some(batch.newest_ms.map_or(millis, |newest| newest.max(millis)));
            if through.is_some_and(|through| millis < through) {
                continue;
            }
            match playback(resource, account, item, played.to_utc()) {
                Some(row) => batch.rows.push(row),
                None => batch.skipped += 1,
            }
        }
        batch
    }
}

impl Client {
    async fn history_page(&self, token: &str, before: Option<i64>) -> Result<HistoryPage> {
        let mut request = self
            .http
            .get(format!("{}/me/player/recently-played", self.api_url))
            .bearer_auth(token)
            .query(&[("limit", PAGE_SIZE)]);
        if let Some(before) = before {
            request = request.query(&[("before", before)]);
        }
        let page: HistoryPage = get_json(request).await?;
        if page.items.len() > PAGE_SIZE {
            return Err(ProviderError::Response);
        }
        Ok(page)
    }

    /// Fetch and store pages until they overlap the last completed sync or history is exhausted.
    pub async fn sync(
        &self,
        storage: &dyn Storage,
        account_id: &str,
        token: &str,
        checkpoints: &dyn HistoryCheckpoints,
    ) -> Result<SyncReport> {
        let fence = storage.begin_sync().await?;
        if self.account(token).await?.id != account_id {
            return Err(ProviderError::AccountMismatch);
        }
        let resource = &manifest().resources[0];
        let mut progress = checkpoints.load().await?;
        let mut report = SyncReport::default();
        loop {
            let before = progress.as_ref().and_then(HistoryCheckpoint::before);
            let page = self.history_page(token, before).await?;
            if page.items.is_empty() {
                finish_backfill(checkpoints, progress.as_ref()).await?;
                return Ok(report);
            }
            let through = progress.as_ref().and_then(HistoryCheckpoint::through);
            let batch = page.batch(resource, account_id, through);
            let next = next_checkpoint(progress.as_ref(), &batch)?;
            report.fetched += page.items.len();
            report.skipped += batch.skipped;
            report = store_snapshot(storage, resource, fence, batch.rows, report).await?;
            if progress.as_ref() != Some(&next) {
                checkpoints.save(progress.as_ref(), &next).await?;
            }
            if matches!(next, HistoryCheckpoint::Complete { .. }) {
                return Ok(report);
            }
            progress = Some(next);
        }
    }
}

fn next_checkpoint(
    previous: Option<&HistoryCheckpoint>,
    batch: &PlaybackBatch,
) -> Result<HistoryCheckpoint> {
    let oldest = batch.oldest_ms.ok_or(ProviderError::Response)?;
    let newest = batch.newest_ms.ok_or(ProviderError::Response)?;
    let through = previous.and_then(HistoryCheckpoint::through);
    let head = match previous {
        Some(HistoryCheckpoint::Backfill {
            newest_ms,
            before_ms,
            ..
        }) => {
            // Spotify documents 'before' as exclusive. A repeated page must not close a gap.
            if newest >= *before_ms {
                return Err(ProviderError::Response);
            }
            *newest_ms
        }
        _ => newest,
    };
    Ok(match through {
        Some(through) if oldest <= through => HistoryCheckpoint::at(head.max(through)),
        _ => HistoryCheckpoint::Backfill {
            through_ms: through,
            newest_ms: head,
            before_ms: oldest,
        },
    })
}

async fn finish_backfill(
    checkpoints: &dyn HistoryCheckpoints,
    progress: Option<&HistoryCheckpoint>,
) -> Result<()> {
    if let Some(HistoryCheckpoint::Backfill {
        newest_ms,
        through_ms,
        ..
    }) = progress
    {
        checkpoints
            .save(progress, &HistoryCheckpoint::at(*newest_ms))
            .await?;
        // Spotify has returned every available page without reaching the old boundary.
        // Keep the recovered plays and let subsequent syncs continue from the new head.
        if through_ms.is_some() {
            return Err(ProviderError::HistoryGap);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "history_test.rs"]
mod tests;
