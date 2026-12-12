mod pagination;
pub use pagination::{SyncActivity, SyncCheckpoints, SyncStage};
pub mod devrev;
pub mod github;
pub mod google;
pub mod playstation;
pub mod spotify;
pub mod steam;
pub mod strava;
pub mod youtube;

use std::time::Duration;

use reqwest::{Client, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{
    Data, Field, FieldType, Manifest, Resource, SourceOrder, Storage, StorageError, Upsert,
};

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("invalid connector configuration")]
    Configuration,
    #[error("invalid connector authorization request")]
    Authorization,
    #[error("provider authorization expired or was rejected")]
    ReconnectRequired,
    #[error("provider account no longer matches the connected account")]
    AccountMismatch,
    #[error("provider rate limit reached; retry after {0} seconds")]
    RateLimited(u64),
    #[error("provider request failed")]
    Request,
    #[error("Spotify history no longer reaches the previous sync boundary")]
    HistoryGap,
    #[error("unexpected provider response")]
    Response,
    #[error(transparent)]
    Storage(#[from] StorageError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    pub display_name: Option<String>,
}

// The host stores these in its credential store. Keep secrets out of Debug and record data.
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: u64,
    pub refresh_expires_in: Option<u64>,
}

pub struct LinkedAccount {
    pub account: Account,
    pub tokens: Tokens,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SyncReport {
    pub fetched: usize,
    pub changed: usize,
    pub skipped: usize,
}

type Result<T> = std::result::Result<T, ProviderError>;

fn http_client() -> Result<Client> {
    Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| ProviderError::Configuration)
}

async fn get_json<T: DeserializeOwned>(request: RequestBuilder) -> Result<T> {
    let response = request.send().await.map_err(|_| ProviderError::Request)?;
    decode_json(checked(response)?).await
}

async fn token_json<T: DeserializeOwned>(request: RequestBuilder) -> Result<T> {
    let response = request.send().await.map_err(|_| ProviderError::Request)?;
    if response.status() == StatusCode::BAD_REQUEST {
        let error: Value = decode_json(response).await?;
        return if matches!(
            error["error"].as_str(),
            Some("invalid_grant" | "invalid_token")
        ) {
            Err(ProviderError::ReconnectRequired)
        } else {
            Err(ProviderError::Request)
        };
    }
    decode_json(checked(response)?).await
}

fn checked(response: reqwest::Response) -> Result<reqwest::Response> {
    match response.status() {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(ProviderError::ReconnectRequired),
        StatusCode::TOO_MANY_REQUESTS => {
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(60)
                .clamp(1, 86400);
            Err(ProviderError::RateLimited(retry_after))
        }
        status if status.is_success() => Ok(response),
        _ => Err(ProviderError::Request),
    }
}

async fn decode_json<T: DeserializeOwned>(mut response: reqwest::Response) -> Result<T> {
    const MAX_RESPONSE: usize = 8 * 1024 * 1024;
    if response
        .content_length()
        .is_some_and(|size| size > MAX_RESPONSE as u64)
    {
        return Err(ProviderError::Response);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ProviderError::Request)? {
        if chunk.len() > MAX_RESPONSE - bytes.len() {
            return Err(ProviderError::Response);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| ProviderError::Response)
}

fn form(params: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params.iter().copied())
        .finish()
}

fn field(kind: FieldType, required: bool, meaning: Option<&str>) -> Field {
    Field {
        kind,
        required,
        nullable: !required,
        meaning: meaning.map(str::to_owned),
        choices: Vec::new(),
        fields: None,
        items: None,
    }
}

fn manifest<const N: usize>(module: &str, resource: &str, fields: [(&str, Field); N]) -> Manifest {
    Manifest {
        module: module.to_owned(),
        resources: vec![Resource {
            name: resource.to_owned(),
            version: 1,
            provider_keys: true,
            fields: fields
                .into_iter()
                .map(|(name, field)| (name.to_owned(), field))
                .collect(),
        }],
    }
}

fn provider_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-.~".contains(&byte))
}

async fn store_snapshot(
    storage: &dyn Storage,
    resource: &Resource,
    fence: i64,
    rows: Vec<(String, Data)>,
    mut report: SyncReport,
) -> Result<SyncReport> {
    for (provider_key, data) in rows {
        let result = storage
            .upsert(
                &resource.name,
                Upsert {
                    schema_version: resource.version,
                    provider_key,
                    order: SourceOrder::Fence(fence),
                    data,
                },
            )
            .await;
        match result {
            Ok(row) => report.changed += usize::from(row.changed),
            Err(StorageError::Deleted) => report.skipped += 1,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(report)
}
