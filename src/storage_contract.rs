use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<ChoiceOption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChoiceOption {
    pub id: String,
    pub label: String,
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
    Float,
    Date,
    Time,
    LocalDatetime,
    Duration,
    Choice,
    Color,
    Url,
    Email,
    Phone,
    TimeZone,
    Markdown,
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
        for (name, field) in &self.fields {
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
            field
                .validate_choices()
                .map_err(|reason| StorageError::Invalid(format!("{name}: {reason}")))?;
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
            let normalized = field
                .kind
                .normalize(value)
                .ok_or_else(|| StorageError::Invalid(format!("invalid value for {name}")))?;
            if field.kind == FieldType::Choice
                && !field
                    .choices
                    .iter()
                    .any(|choice| normalized.as_str() == Some(choice.id.as_str()))
            {
                return Err(StorageError::Invalid(format!("invalid choice for {name}")));
            }
            *value = normalized;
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

impl Field {
    fn validate_choices(&self) -> std::result::Result<(), &'static str> {
        if self.kind != FieldType::Choice {
            return if self.choices.is_empty() {
                Ok(())
            } else {
                Err("only choice fields accept choices")
            };
        }
        if self.choices.is_empty() {
            return Err("choice fields require options");
        }
        let mut ids = BTreeSet::new();
        for choice in &self.choices {
            if choice.id.is_empty()
                || !choice
                    .id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_-.".contains(&byte))
                || choice.label.trim().is_empty()
                || choice.label.contains('\0')
                || !ids.insert(&choice.id)
            {
                return Err("choice options require distinct IDs and nonempty labels");
            }
        }
        Ok(())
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
