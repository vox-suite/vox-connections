use super::*;
use crate::{ActivityFunction, ActivityPolicy, ProjectRecords};
use crate::{
    CheckStatus, ConnectorFunction, FunctionOperation, ModelAccess, ModuleFunction, ReadRecords,
    RegisteredFunction,
};

pub(super) static FUNCTIONS: &[RegisteredFunction] = &[
    ReadRecords(GAMES).register(
        MODULE,
        ("get_playstation_games", "Get PlayStation games", "gamepad"),
    ),
    ProjectRecords(ActivityFunction::new(GAMES, ActivityPolicy::Optional)).register(
        MODULE,
        (
            "format_console_activity",
            "Format console activity",
            "joystick",
        ),
        ModelAccess::None,
    ),
    RegisteredFunction::new(&SyncGames),
    CheckStatus::register(
        MODULE,
        (
            "check_playstation_sync",
            "Check PlayStation sync",
            "monitor-check",
        ),
    ),
];

pub struct SyncGames;

impl ModuleFunction for SyncGames {
    const MODULE: &'static str = MODULE;
    const FUNCTION: ConnectorFunction = ConnectorFunction::standard(
        (
            "sync_playstation_games",
            "Sync PlayStation games",
            "gamepad-2",
        ),
        FunctionOperation::Sync,
        GAMES,
        ModelAccess::None,
    );
}

impl SyncGames {
    pub async fn invoke(
        &self,
        client: &Client,
        storage: &dyn Storage,
        account: &str,
        token: &str,
        checkpoints: &dyn SyncCheckpoints,
    ) -> Result<SyncReport> {
        client.sync(storage, account, token, checkpoints).await
    }
}
