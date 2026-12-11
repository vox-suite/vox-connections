use super::*;
use crate::{ModuleSpec, ProjectedRecord, Receipt};

#[derive(Debug, PartialEq, Eq)]
pub enum ActivityChange {
    Upsert(ProjectedRecord),
    Withdraw(Receipt),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ActivityPolicy {
    Required,
    Optional,
    WithdrawWhen(fn(&Data) -> bool),
}

#[derive(Debug)]
pub struct ActivityFunction {
    pub(super) resource: &'static str,
    policy: ActivityPolicy,
}

impl ActivityFunction {
    pub(crate) const fn new(resource: &'static str, policy: ActivityPolicy) -> Self {
        Self { resource, policy }
    }

    pub(crate) fn validate(&self, export: &Export) -> Result<()> {
        if export.id != "activity"
            || export.resource != self.resource
            || export.schema != ACTIVITY_SCHEMA
            || export.activity.is_none()
        {
            return Err(StorageError::Invalid("invalid activity export".into()));
        }
        Ok(())
    }

    pub(super) fn project(
        &self,
        export: &Export,
        record: Record,
    ) -> Result<Option<ActivityChange>> {
        if let ActivityPolicy::WithdrawWhen(withdraw) = self.policy
            && withdraw(&record.data)
        {
            return Ok(Some(ActivityChange::Withdraw(record.receipt)));
        }
        match export.project(&record.data) {
            Some(data) => Ok(Some(ActivityChange::Upsert(ProjectedRecord {
                receipt: record.receipt,
                data,
            }))),
            None if matches!(self.policy, ActivityPolicy::Required) => {
                Err(StorageError::Invalid("invalid committed activity".into()))
            }
            None => Ok(None),
        }
    }

    /// Read the committed source under the host's guard; delivery retains that guard.
    pub async fn invoke<G, F>(
        &self,
        export: &Export,
        read: impl FnOnce() -> F,
    ) -> Result<(Option<ActivityChange>, G)>
    where
        F: std::future::Future<Output = Result<(Option<Record>, G)>>,
    {
        self.validate(export)?;
        let (record, guard) = read().await?;
        let change = match record {
            Some(record) => self.project(export, record)?,
            None => None,
        };
        Ok((change, guard))
    }
}

impl ModuleSpec {
    pub fn activity_function(&self, export: &Export) -> Result<&'static ActivityFunction> {
        self.functions
            .iter()
            .filter(|entry| entry.belongs_to(&self.id))
            .find_map(|entry| {
                let function = &entry.descriptor;
                if function.resource == Some(&export.resource)
                    && (function.event_export == Some(export.id)
                        || function.export_id == Some(export.id))
                {
                    entry.activity
                } else {
                    None
                }
            })
            .ok_or(StorageError::NotFound)
    }
}
