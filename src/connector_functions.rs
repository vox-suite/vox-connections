use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    ACTIVITY_SCHEMA, ConnectorFunction, Data, Export, FunctionOperation, ModelAccess, Page, Record,
    RegisteredFunction, Result, Storage, StorageError,
};

mod activity;
pub(crate) use activity::ActivityPolicy;
pub use activity::{ActivityChange, ActivityFunction};

type Name = (&'static str, &'static str, &'static str);

impl ConnectorFunction {
    pub(crate) const fn standard(
        name: Name,
        operation: FunctionOperation,
        resource: &'static str,
        access: ModelAccess,
    ) -> Self {
        use FunctionOperation::*;
        let (purpose, input_schema, output_schema) = match operation {
            Read => (
                "Read stored records for one linked account.",
                "vox.record_query.v1",
                "vox.connector_records.v1",
            ),
            Project => (
                "Format stored records for Timeline.",
                "vox.record_query.v1",
                ACTIVITY_SCHEMA,
            ),
            Sync => (
                "Fetch provider data and save it in Vox.",
                "vox.connector_account.v1",
                "vox.import_accepted.v1",
            ),
            Import => (
                "Import a user-supplied archive into Vox.",
                "vox.connector_file.v1",
                "vox.import_accepted.v1",
            ),
            Status => (
                "Check whether Vox has linked and synced this source.",
                "vox.connector_status_query.v1",
                "vox.connector_status.v1",
            ),
            Emit => panic!("emit functions declare their event schemas"),
        };
        Self {
            id: name.0,
            label: name.1,
            icon: name.2,
            purpose,
            operation,
            resource: if matches!(operation, Status) {
                None
            } else {
                Some(resource)
            },
            input_schema,
            output_schema,
            event_export: None,
            export_id: if matches!(operation, Project) {
                Some("activity")
            } else {
                None
            },
            model_access: access,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordQuery {
    pub instance_id: Uuid,
    pub record_id: Option<Uuid>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Serialize)]
pub struct RecordPage {
    pub resource: &'static str,
    #[serde(flatten)]
    pub page: Page,
}

/// Read capability scoped by the host to the selected tenant and instance.
#[async_trait::async_trait]
pub trait RecordReader: Send + Sync {
    async fn get(&self, resource: &str, id: Uuid) -> Result<Option<Record>>;
    async fn list(&self, resource: &str, cursor: Option<&str>, limit: u32) -> Result<Page>;
}

#[async_trait::async_trait]
impl<T: Storage + ?Sized> RecordReader for T {
    async fn get(&self, resource: &str, id: Uuid) -> Result<Option<Record>> {
        Storage::get(self, resource, id).await
    }

    async fn list(&self, resource: &str, cursor: Option<&str>, limit: u32) -> Result<Page> {
        Storage::list(self, resource, cursor, limit).await
    }
}

pub struct ReadRecords(pub(crate) &'static str);

impl ReadRecords {
    pub(crate) const fn register(
        &'static self,
        module: &'static str,
        name: Name,
    ) -> RegisteredFunction {
        RegisteredFunction::named(
            module,
            ConnectorFunction::standard(name, FunctionOperation::Read, self.0, ModelAccess::None),
            self,
        )
    }

    pub async fn invoke(
        &self,
        storage: &dyn RecordReader,
        query: &RecordQuery,
    ) -> Result<RecordPage> {
        let limit = query.limit.unwrap_or(20);
        if !(1..=100).contains(&limit)
            || query
                .cursor
                .as_ref()
                .is_some_and(|cursor| cursor.len() > 1024)
            || (query.record_id.is_some() && (query.cursor.is_some() || query.limit.is_some()))
        {
            return Err(StorageError::Invalid(
                "invalid connector record query".into(),
            ));
        }
        let page = match query.record_id {
            Some(id) => Page {
                records: storage.get(self.0, id).await?.into_iter().collect(),
                next_cursor: None,
            },
            None => storage.list(self.0, query.cursor.as_deref(), limit).await?,
        };
        Ok(RecordPage {
            resource: self.0,
            page,
        })
    }
}

#[derive(Serialize)]
pub struct ActivityPage {
    pub schema: &'static str,
    pub records: Vec<Data>,
    pub next_cursor: Option<String>,
}

pub struct ProjectRecords(pub(crate) ActivityFunction);

impl ProjectRecords {
    pub(crate) const fn register(
        &'static self,
        module: &'static str,
        name: Name,
        access: ModelAccess,
    ) -> RegisteredFunction {
        RegisteredFunction::named(
            module,
            ConnectorFunction::standard(name, FunctionOperation::Project, self.0.resource, access),
            self,
        )
        .with_activity(&self.0)
    }

    pub async fn invoke(
        &self,
        storage: &dyn RecordReader,
        export: &Export,
        query: &RecordQuery,
    ) -> Result<ActivityPage> {
        self.0.validate(export)?;
        let page = ReadRecords(self.0.resource)
            .invoke(storage, query)
            .await?
            .page;
        let mut records = Vec::new();
        for record in page.records {
            if let Some(ActivityChange::Upsert(activity)) = self.0.project(export, record)? {
                records.push(activity.data);
            }
        }
        Ok(ActivityPage {
            schema: export.schema,
            records,
            next_cursor: page.next_cursor,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusQuery {
    pub instance_id: Option<Uuid>,
}

pub struct StatusSource {
    pub instance_id: Uuid,
    pub state: String,
    pub last_synced_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
pub struct SourceStatus {
    pub state: String,
    pub last_synced_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
pub struct StatusReport {
    pub sources: Vec<SourceStatus>,
}

pub struct CheckStatus;

impl CheckStatus {
    pub(crate) const fn register(module: &'static str, name: Name) -> RegisteredFunction {
        RegisteredFunction::named(
            module,
            ConnectorFunction::standard(
                name,
                FunctionOperation::Status,
                "",
                ModelAccess::LinkedStatus,
            ),
            &Self,
        )
    }

    /// The host supplies status rows scoped to this tenant and connector.
    pub async fn invoke<E, F>(
        &self,
        query: &StatusQuery,
        read: impl FnOnce() -> F,
    ) -> std::result::Result<StatusReport, E>
    where
        F: std::future::Future<Output = std::result::Result<Vec<StatusSource>, E>>,
    {
        let sources = read()
            .await?
            .into_iter()
            .filter(|row| query.instance_id.is_none_or(|id| id == row.instance_id))
            .map(|row| SourceStatus {
                state: row.state,
                last_synced_at: row.last_synced_at,
            })
            .collect();
        Ok(StatusReport { sources })
    }
}

#[cfg(test)]
mod tests;
