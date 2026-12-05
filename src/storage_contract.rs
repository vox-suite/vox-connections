use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, SecondsFormat, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

pub type Data = Map<String, Value>;
pub type Result<T> = std::result::Result<T, StorageError>;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum StorageError {
    #[error("invalid storage request: {0}")]
    Invalid(String),
    #[error("storage grant is inactive")]
    Denied,
    #[error("resource or record was not found")]
    NotFound,
    #[error("record revision has changed")]
    Conflict,
    #[error("resource schema has changed")]
    SchemaConflict,
    #[error("operation ID was already used for a different request")]
    OperationConflict,
    #[error("sync run or source revision is stale")]
    StaleSync,
    #[error("source record was deleted")]
    Deleted,
    #[error("storage backend unavailable")]
    Backend,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub module: String,
    pub resources: Vec<Resource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resource {
    pub name: String,
    pub version: i32,
    pub provider_keys: bool,
    pub fields: BTreeMap<String, Field>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    #[serde(rename = "type")]
    pub kind: FieldType,
    pub required: bool,
    pub nullable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meaning: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    Text,
    Boolean,
    Integer,
    Decimal,
    Id,
    Instant,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 48
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

impl Manifest {
    pub fn validate(&self) -> Result<()> {
        if !valid_name(&self.module) {
            return Err(StorageError::Invalid("invalid module name".into()));
        }
        let mut names = BTreeSet::new();
        for resource in &self.resources {
            resource.validate()?;
            if !names.insert(&resource.name) {
                return Err(StorageError::Invalid("duplicate resource".into()));
            }
        }
        Ok(())
    }
}

impl Resource {
    pub fn validate(&self) -> Result<()> {
        if !valid_name(&self.name) || self.version < 1 || self.fields.len() > 128 {
            return Err(StorageError::Invalid("invalid resource declaration".into()));
        }
        for name in self.fields.keys() {
            if !valid_name(name)
                || matches!(
                    name.as_str(),
                    "id" | "tenant_id"
                        | "instance_id"
                        | "provider_key"
                        | "provider_revision"
                        | "revision"
                        | "created_at"
                        | "updated_at"
                        | "deleted_at"
                        | "tableoid"
                        | "xmin"
                        | "xmax"
                        | "cmin"
                        | "cmax"
                        | "ctid"
                )
            {
                return Err(StorageError::Invalid(format!("invalid field name {name}")));
            }
        }
        Ok(())
    }

    pub fn normalize(&self, mut data: Data) -> Result<Data> {
        for (name, value) in &mut data {
            let field = self
                .fields
                .get(name)
                .ok_or_else(|| StorageError::Invalid(format!("unknown field {name}")))?;
            if value.is_null() && field.nullable {
                continue;
            }
            *value = field
                .kind
                .normalize(value)
                .ok_or_else(|| StorageError::Invalid(format!("invalid value for {name}")))?;
        }
        for (name, field) in &self.fields {
            if !data.contains_key(name) {
                if field.required {
                    return Err(StorageError::Invalid(format!("missing field {name}")));
                }
                if field.nullable {
                    data.insert(name.clone(), Value::Null);
                }
            }
        }
        Ok(data)
    }
}

impl FieldType {
    fn normalize(self, value: &Value) -> Option<Value> {
        match self {
            Self::Text => value
                .as_str()
                .filter(|text| !text.contains('\0'))
                .map(Value::from),
            Self::Boolean => value.as_bool().map(Value::from),
            Self::Integer => Some(Value::from(
                value.as_str()?.parse::<i64>().ok()?.to_string(),
            )),
            Self::Decimal => Some(Value::from(
                Decimal::from_str_exact(value.as_str()?)
                    .ok()?
                    .normalize()
                    .to_string(),
            )),
            Self::Id => Some(Value::from(
                Uuid::parse_str(value.as_str()?).ok()?.to_string(),
            )),
            Self::Instant => {
                let timestamp = DateTime::parse_from_rfc3339(value.as_str()?).ok()?;
                if timestamp.timestamp_subsec_nanos() % 1000 != 0
                    || timestamp.timestamp_subsec_nanos() >= 1_000_000_000
                {
                    return None;
                }
                Some(Value::from(
                    timestamp
                        .with_timezone(&Utc)
                        .to_rfc3339_opts(SecondsFormat::AutoSi, true),
                ))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRef {
    pub instance_id: Uuid,
    pub resource: String,
    pub record_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub source: SourceRef,
    pub revision: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub receipt: Receipt,
    pub schema_version: i32,
    pub data: Data,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    pub records: Vec<Record>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Create {
    pub operation_id: Uuid,
    pub schema_version: i32,
    pub data: Data,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Update {
    pub operation_id: Uuid,
    pub schema_version: i32,
    pub expected_revision: i64,
    pub data: Data,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Delete {
    pub operation_id: Uuid,
    pub expected_revision: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Upsert {
    pub schema_version: i32,
    pub provider_key: String,
    pub order: SourceOrder,
    pub data: Data,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceOrder {
    Revision(i64),
    Fence(i64),
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upserted {
    pub receipt: Receipt,
    pub changed: bool,
}

#[async_trait::async_trait]
pub trait Storage: Send + Sync {
    async fn create(&self, resource: &str, input: Create) -> Result<Receipt>;
    async fn get(&self, resource: &str, id: Uuid) -> Result<Option<Record>>;
    async fn list(&self, resource: &str, cursor: Option<&str>, limit: u32) -> Result<Page>;
    async fn update(&self, resource: &str, id: Uuid, input: Update) -> Result<Receipt>;
    async fn delete(&self, resource: &str, id: Uuid, input: Delete) -> Result<Receipt>;
    async fn begin_sync(&self) -> Result<i64>;
    async fn upsert(&self, resource: &str, input: Upsert) -> Result<Upserted>;
}
