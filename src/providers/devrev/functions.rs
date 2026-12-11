use super::*;
use crate::{ActivityFunction, ActivityPolicy, ProjectRecords};
use crate::{
    CheckStatus, ConnectorFunction, FunctionOperation, ModelAccess, ModuleFunction, ReadRecords,
    RegisteredFunction,
};

pub(super) static FUNCTIONS: &[RegisteredFunction] = &[
    ReadRecords(WORK).register(
        MODULE,
        ("get_assigned_work", "Get assigned work", "clipboard-list"),
    ),
    ProjectRecords(ActivityFunction::new(WORK, ActivityPolicy::Required)).register(
        MODULE,
        ("format_work_updates", "Format work updates", "list-checks"),
        ModelAccess::None,
    ),
    RegisteredFunction::new(&SyncWork),
    CheckStatus::register(
        MODULE,
        ("check_work_sync", "Check work sync", "clipboard-check"),
    ),
];

pub struct SyncWork;

impl ModuleFunction for SyncWork {
    const MODULE: &'static str = MODULE;
    const FUNCTION: ConnectorFunction = ConnectorFunction::standard(
        ("sync_assigned_work", "Sync assigned work", "clipboard-copy"),
        FunctionOperation::Sync,
        WORK,
        ModelAccess::None,
    );
}

impl SyncWork {
    pub async fn invoke(
        &self,
        client: &Client,
        storage: &dyn Storage,
        account: &str,
        token: &str,
    ) -> Result<SyncReport> {
        client.sync(storage, account, token).await
    }
}
