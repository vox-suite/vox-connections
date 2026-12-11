use super::*;
use crate::{ActivityFunction, ActivityPolicy, ProjectRecords};
use crate::{
    CheckStatus, ConnectorFunction, FunctionOperation, ModelAccess, ModuleFunction, ReadRecords,
    RegisteredFunction,
};

pub(super) static FUNCTIONS: &[RegisteredFunction] = &[
    ReadRecords(WATCH_HISTORY).register(
        MODULE,
        ("get_videos_watched", "Get videos watched", "video"),
    ),
    ProjectRecords(ActivityFunction::new(
        WATCH_HISTORY,
        ActivityPolicy::Required,
    ))
    .register(
        MODULE,
        (
            "format_watch_history",
            "Format watch history",
            "clapperboard",
        ),
        ModelAccess::None,
    ),
    RegisteredFunction::new(&ImportHistory),
    CheckStatus::register(
        MODULE,
        (
            "check_watch_history_import",
            "Check watch import",
            "circle-play",
        ),
    ),
];

pub struct ImportHistory;

impl ModuleFunction for ImportHistory {
    const MODULE: &'static str = MODULE;
    const FUNCTION: ConnectorFunction = ConnectorFunction::standard(
        ("import_youtube_takeout", "Import YouTube Takeout", "film"),
        FunctionOperation::Import,
        WATCH_HISTORY,
        ModelAccess::None,
    );
}

impl ImportHistory {
    pub async fn invoke(&self, storage: &dyn Storage, contents: &[u8]) -> Result<SyncReport> {
        import(storage, contents).await
    }
}
