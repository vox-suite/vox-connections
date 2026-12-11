use super::*;
use crate::{ActivityFunction, ActivityPolicy, ProjectRecords};
use crate::{
    CheckStatus, ConnectorFunction, FunctionOperation, ModelAccess, ModuleFunction, ReadRecords,
    RegisteredFunction,
};

fn cancelled(data: &Data) -> bool {
    data.get("status").and_then(Value::as_str) == Some("cancelled")
}

pub(super) static CALENDAR_FUNCTIONS: &[RegisteredFunction] = &[
    ReadRecords(Kind::Calendar.resource()).register(
        Kind::Calendar.module(),
        (
            "get_calendar_events",
            "Get calendar events",
            "calendar-days",
        ),
    ),
    ProjectRecords(ActivityFunction::new(
        Kind::Calendar.resource(),
        ActivityPolicy::WithdrawWhen(cancelled),
    ))
    .register(
        Kind::Calendar.module(),
        (
            "format_calendar_agenda",
            "Format calendar agenda",
            "calendar-range",
        ),
        ModelAccess::None,
    ),
    RegisteredFunction::new(&SyncCalendar),
    CheckStatus::register(
        Kind::Calendar.module(),
        (
            "check_calendar_sync",
            "Check calendar sync",
            "calendar-check",
        ),
    ),
];

pub struct SyncCalendar;

impl ModuleFunction for SyncCalendar {
    const MODULE: &'static str = Kind::Calendar.module();
    const FUNCTION: ConnectorFunction = ConnectorFunction::standard(
        (
            "sync_calendar_events",
            "Sync calendar events",
            "calendar-sync",
        ),
        FunctionOperation::Sync,
        Kind::Calendar.resource(),
        ModelAccess::None,
    );
}

impl SyncCalendar {
    pub async fn invoke(
        &self,
        client: &Client,
        storage: &dyn Storage,
        account: &str,
        token: &str,
        checkpoints: &dyn SyncCheckpoints,
    ) -> Result<SyncReport> {
        client
            .sync(Kind::Calendar, storage, account, token, checkpoints)
            .await
    }
}

pub(super) static GMAIL_FUNCTIONS: &[RegisteredFunction] = &[
    ReadRecords(Kind::Gmail.resource()).register(
        Kind::Gmail.module(),
        ("get_email_metadata", "Get email metadata", "mails"),
    ),
    RegisteredFunction::new(&SyncInbox),
    CheckStatus::register(
        Kind::Gmail.module(),
        ("check_inbox_sync", "Check inbox sync", "mail-check"),
    ),
];

pub struct SyncInbox;

impl ModuleFunction for SyncInbox {
    const MODULE: &'static str = Kind::Gmail.module();
    const FUNCTION: ConnectorFunction = ConnectorFunction::standard(
        ("sync_inbox_metadata", "Sync inbox metadata", "inbox"),
        FunctionOperation::Sync,
        Kind::Gmail.resource(),
        ModelAccess::None,
    );
}

impl SyncInbox {
    pub async fn invoke(
        &self,
        client: &Client,
        storage: &dyn Storage,
        account: &str,
        token: &str,
        checkpoints: &dyn SyncCheckpoints,
    ) -> Result<SyncReport> {
        client
            .sync(Kind::Gmail, storage, account, token, checkpoints)
            .await
    }
}
