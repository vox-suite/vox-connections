use reqwest::{RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use super::{ProviderError, Result, SyncReport, checked, decode_json, store_snapshot};
use crate::{Data, Resource, Storage};

/// An optional activity snapshot for an account checkpoint's reserved `_activity` field.
/// Use an identifier already scoped to the linked account as the unit, never provider payloads.
#[derive(Clone, Serialize, Deserialize)]
pub struct SyncActivity {
    pub stage: SyncStage,
    pub unit: String,
    pub page: usize,
    pub completed: usize,
    pub total: usize,
    pub counts: SyncReport,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncStage {
    Scanning,
    Resuming,
    PageSaved,
    UnitCompleted,
    Paused,
}

/// A private, account-scoped cursor. The host must atomically compare the expected state.
#[async_trait::async_trait]
pub trait SyncCheckpoints: Send + Sync {
    async fn load(&self) -> crate::Result<Option<Value>>;
    async fn save(&self, expected: Option<&Value>, next: Option<&Value>) -> crate::Result<()>;
}

pub(super) struct PageSync<'a> {
    storage: &'a dyn Storage,
    checkpoints: &'a dyn SyncCheckpoints,
    resource: &'a Resource,
    expected: Option<Value>,
    fence: i64,
    pub report: SyncReport,
}

impl<'a> PageSync<'a> {
    pub async fn begin(
        storage: &'a dyn Storage,
        resource: &'a Resource,
        checkpoints: &'a dyn SyncCheckpoints,
    ) -> Result<Self> {
        Ok(Self {
            storage,
            checkpoints,
            resource,
            fence: storage.begin_sync().await?,
            expected: checkpoints.load().await?,
            report: SyncReport::default(),
        })
    }

    pub fn cursor<T: DeserializeOwned>(&self) -> Result<Option<T>> {
        self.expected
            .clone()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| ProviderError::Response)
    }

    pub async fn advance<T: Serialize>(&mut self, state: Option<&T>) -> Result<()> {
        let next = state
            .map(serde_json::to_value)
            .transpose()
            .map_err(|_| ProviderError::Response)?;
        if next != self.expected {
            self.checkpoints
                .save(self.expected.as_ref(), next.as_ref())
                .await?;
            self.expected = next;
        }
        Ok(())
    }

    pub async fn page_token(
        &mut self,
        previous: Option<&PageToken>,
        next: Option<String>,
    ) -> Result<Option<PageToken>> {
        match PageToken::next(previous, next) {
            Ok(token) => Ok(token),
            Err(error) => {
                self.advance::<Value>(None).await?;
                Err(error)
            }
        }
    }

    pub async fn store(&mut self, fetched: usize, rows: Vec<(String, Data)>) -> Result<()> {
        self.report.fetched += fetched;
        self.report.skipped += fetched - rows.len();
        self.report = store_snapshot(
            self.storage,
            self.resource,
            self.fence,
            rows,
            std::mem::take(&mut self.report),
        )
        .await?;
        Ok(())
    }
}

/// None indicates the provider specifically rejected the saved cursor.
pub(super) async fn cursor_page<T: DeserializeOwned>(
    request: RequestBuilder,
    expired: &[StatusCode],
) -> Result<Option<T>> {
    let response = request.send().await.map_err(|_| ProviderError::Request)?;
    if expired.contains(&response.status()) {
        return Ok(None);
    }
    decode_json(checked(response)?).await.map(Some)
}

/// Brent's cycle detection retains a single comparison token across pages and restarts.
/// The comparison window doubles whenever a new anchor is chosen.
#[derive(Debug, Clone, serde::Deserialize, Serialize)]
pub(super) struct PageToken {
    pub value: String,
    anchor: String,
    window: u64,
    distance: u64,
}

impl PageToken {
    pub fn next(previous: Option<&Self>, next: Option<String>) -> Result<Option<Self>> {
        let Some(value) = next else { return Ok(None) };
        if value.is_empty() {
            return Err(ProviderError::Response);
        }
        let Some(prior) = previous else {
            return Ok(Some(Self {
                anchor: value.clone(),
                value,
                window: 1,
                distance: 0,
            }));
        };
        if value == prior.value || value == prior.anchor {
            return Err(ProviderError::Response);
        }
        let distance = prior.distance + 1;
        let (anchor, window, distance) = if distance >= prior.window {
            (value.clone(), prior.window.saturating_mul(2), 0)
        } else {
            (prior.anchor.clone(), prior.window, distance)
        };
        Ok(Some(Self {
            value,
            anchor,
            window,
            distance,
        }))
    }
}

#[cfg(test)]
#[path = "pagination_test_support.rs"]
pub(super) mod test_support;
