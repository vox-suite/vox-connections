use super::*;
use crate::{ActivityFunction, ActivityPolicy, ProjectRecords};
use crate::{
    CheckStatus, ConnectorFunction, FunctionOperation, ModelAccess, ModuleFunction, ReadRecords,
    RegisteredFunction,
};

pub struct RepositorySelection<'a> {
    pub repositories: &'a [String],
    pub since: Option<DateTime<Utc>>,
    pub branch_heads: &'a mut BranchHeads,
}

pub(super) static FUNCTIONS: &[RegisteredFunction] = &[
    ReadRecords(ACTIVITY).register(
        MODULE,
        (
            "get_commits_and_pull_requests",
            "Get commits and PRs",
            "git-pull-request",
        ),
    ),
    ProjectRecords(ActivityFunction::new(ACTIVITY, ActivityPolicy::Required)).register(
        MODULE,
        (
            "format_repository_activity",
            "Format repository activity",
            "git-commit-horizontal",
        ),
        ModelAccess::SelectedAccount,
    ),
    RegisteredFunction::new(&SyncRepositories),
    CheckStatus::register(
        MODULE,
        (
            "check_repository_sync",
            "Check repository sync",
            "folder-check",
        ),
    ),
];

pub struct SyncRepositories;

impl ModuleFunction for SyncRepositories {
    const MODULE: &'static str = MODULE;
    const FUNCTION: ConnectorFunction = ConnectorFunction::standard(
        (
            "sync_selected_repositories",
            "Sync selected repos",
            "git-branch",
        ),
        FunctionOperation::Sync,
        ACTIVITY,
        ModelAccess::None,
    );
}

impl SyncRepositories {
    pub async fn invoke(
        &self,
        client: &Client,
        storage: &dyn Storage,
        account: &str,
        token: &str,
        selection: RepositorySelection<'_>,
    ) -> Result<SyncReport> {
        client
            .sync(
                storage,
                account,
                token,
                selection.repositories,
                selection.since,
                selection.branch_heads,
            )
            .await
    }
}
