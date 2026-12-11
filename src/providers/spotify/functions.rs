use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Client, HistoryCheckpoints, MODULE, PLAYBACK};
use crate::providers::{ProviderError, SyncReport};
use crate::{
    ACTIVITY_SCHEMA, ConnectorFunction, Export, FunctionOperation, InstantRangeReader, ModelAccess,
    ModuleFunction, Page, ProjectedRecord, Record, RegisteredFunction, Result, Storage,
    StorageError,
};

pub(super) static FUNCTIONS: &[RegisteredFunction] = &[
    RegisteredFunction::new(&GetSongsPlayed),
    RegisteredFunction::new(&SyncSongsPlayed),
    RegisteredFunction::new(&EmitSongsPlayedEvent),
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SongRange {
    pub instance_id: Uuid,
    pub start_at: DateTime<Utc>,
    pub end_at: DateTime<Utc>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

pub struct GetSongsPlayed;

impl GetSongsPlayed {
    pub const FUNCTION: ConnectorFunction = ConnectorFunction {
        id: "get_songs_played",
        label: "Get songs",
        icon: "list-music",
        purpose: "Get songs played between start_at (inclusive) and end_at (exclusive), using RFC 3339 timestamps.",
        operation: FunctionOperation::Read,
        resource: Some(PLAYBACK),
        input_schema: "vox.spotify.song_range.v1",
        output_schema: "vox.connector_records.v1",
        event_export: None,
        export_id: None,
        model_access: ModelAccess::DisplaySelectedAccount,
    };

    /// The host binds the reader to the tenant and query.instance_id before invoking.
    pub async fn invoke(&self, reader: &dyn InstantRangeReader, query: &SongRange) -> Result<Page> {
        let limit = query.limit.unwrap_or(20);
        if query.start_at >= query.end_at || !(1..=100).contains(&limit) {
            return Err(StorageError::Invalid(
                "invalid record range or cursor".into(),
            ));
        }
        reader
            .list_by_instant(
                PLAYBACK,
                "played_at",
                query.start_at..query.end_at,
                query.cursor.as_deref(),
                limit,
            )
            .await
    }
}

impl ModuleFunction for GetSongsPlayed {
    const MODULE: &'static str = MODULE;
    const FUNCTION: ConnectorFunction = Self::FUNCTION;
}

pub struct SyncSongsPlayed;

impl SyncSongsPlayed {
    pub const FUNCTION: ConnectorFunction = ConnectorFunction {
        id: "sync_songs_played",
        label: "Sync songs",
        icon: "music",
        purpose: "Fetch recent plays and save them in Spotify’s Songs played table.",
        operation: FunctionOperation::Sync,
        resource: Some(PLAYBACK),
        input_schema: "vox.connector_account.v1",
        output_schema: "vox.import_accepted.v1",
        event_export: None,
        export_id: None,
        model_access: ModelAccess::None,
    };

    pub async fn invoke(
        &self,
        client: &Client,
        storage: &dyn Storage,
        account_id: &str,
        token: &str,
        checkpoints: &dyn HistoryCheckpoints,
    ) -> std::result::Result<SyncReport, ProviderError> {
        client.sync(storage, account_id, token, checkpoints).await
    }
}

impl ModuleFunction for SyncSongsPlayed {
    const MODULE: &'static str = MODULE;
    const FUNCTION: ConnectorFunction = Self::FUNCTION;
}

pub struct EmitSongsPlayedEvent;

impl EmitSongsPlayedEvent {
    pub const FUNCTION: ConnectorFunction = ConnectorFunction {
        id: "emit_songs_played_event",
        label: "Emit songs played event",
        icon: "radio",
        purpose: "Publish a committed change to Songs played for linked subscribers.",
        operation: FunctionOperation::Emit,
        resource: Some(PLAYBACK),
        input_schema: "vox.record_committed.v1",
        output_schema: "vox.record_change.v1",
        event_export: Some("activity"),
        export_id: None,
        model_access: ModelAccess::None,
    };

    /// Read the committed play under the host's authorization guard and project its activity.
    /// The host keeps the guard alive until the subscriber has accepted the projection.
    pub async fn invoke<G, F>(
        &self,
        export: &Export,
        read: impl FnOnce() -> F,
    ) -> Result<(Option<ProjectedRecord>, G)>
    where
        F: std::future::Future<Output = Result<(Option<Record>, G)>>,
    {
        if export.resource != PLAYBACK
            || export.schema != ACTIVITY_SCHEMA
            || export.activity.is_none()
            || Some(export.id) != Self::FUNCTION.event_export
        {
            return Err(StorageError::Invalid(
                "invalid Spotify activity export".into(),
            ));
        }
        let (record, guard) = read().await?;
        let Some(record) = record else {
            return Ok((None, guard));
        };
        let data = export
            .project(&record.data)
            .ok_or_else(|| StorageError::Invalid("invalid committed Spotify play".into()))?;
        Ok((
            Some(ProjectedRecord {
                receipt: record.receipt,
                data,
            }),
            guard,
        ))
    }
}

impl ModuleFunction for EmitSongsPlayedEvent {
    const MODULE: &'static str = MODULE;
    const FUNCTION: ConnectorFunction = Self::FUNCTION;
}

#[cfg(test)]
#[path = "functions_test.rs"]
mod tests;
