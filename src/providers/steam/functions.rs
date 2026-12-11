use super::*;
use crate::{ActivityFunction, ActivityPolicy, ProjectRecords};
use crate::{
    CheckStatus, ConnectorFunction, FunctionOperation, ModelAccess, ModuleFunction, ReadRecords,
    RegisteredFunction,
};

pub(super) static FUNCTIONS: &[RegisteredFunction] = &[
    ReadRecords(GAMES).register(
        MODULE,
        ("get_steam_playtime", "Get Steam playtime", "timer"),
    ),
    ProjectRecords(ActivityFunction::new(GAMES, ActivityPolicy::Optional)).register(
        MODULE,
        ("format_steam_activity", "Format Steam activity", "trophy"),
        ModelAccess::None,
    ),
    RegisteredFunction::new(&SyncPlaytime),
    CheckStatus::register(
        MODULE,
        ("check_steam_sync", "Check Steam sync", "timer-reset"),
    ),
];

pub struct SyncPlaytime;

impl ModuleFunction for SyncPlaytime {
    const MODULE: &'static str = MODULE;
    const FUNCTION: ConnectorFunction = ConnectorFunction::standard(
        ("sync_steam_playtime", "Sync Steam playtime", "hourglass"),
        FunctionOperation::Sync,
        GAMES,
        ModelAccess::None,
    );
}

impl SyncPlaytime {
    pub async fn invoke(
        &self,
        client: &Client,
        storage: &dyn Storage,
        account: &str,
    ) -> Result<SyncReport> {
        client.sync(storage, account).await
    }
}
