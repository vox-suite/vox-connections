use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

pub type Data = Map<String, Value>;
pub type Result<T> = std::result::Result<T, StorageError>;

const MAX_OBJECT_FIELDS: usize = 128;
const MAX_LIST_ITEMS: usize = 1024;
const MAX_CONTAINER_DEPTH: usize = 16;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<BTreeMap<String, Field>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Box<Field>>,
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
    Object,
    List,
    RecordRef,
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
        if !valid_name(&self.name) || self.version < 1 {
            return Err(StorageError::Invalid("invalid resource declaration".into()));
        }
        validate_fields(&self.fields, 0)
    }

    pub fn normalize(&self, data: Data) -> Result<Data> {
        normalize_fields(&self.fields, data, "", 0)
    }
}

fn validate_fields(fields: &BTreeMap<String, Field>, depth: usize) -> Result<()> {
    if fields.len() > MAX_OBJECT_FIELDS {
        return Err(StorageError::Invalid("too many declared fields".into()));
    }
    for (name, field) in fields {
        let reserved = depth == 0
            && matches!(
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
            );
        if !valid_name(name) || reserved {
            return Err(StorageError::Invalid(format!("invalid field name {name}")));
        }
        field.validate_at(name, depth)?;
    }
    Ok(())
}

fn normalize_fields(
    fields: &BTreeMap<String, Field>,
    mut data: Data,
    parent: &str,
    depth: usize,
) -> Result<Data> {
    for (name, value) in &mut data {
        let path = field_path(parent, name);
        let field = fields
            .get(name)
            .ok_or_else(|| StorageError::Invalid(format!("unknown field {path}")))?;
        *value = field.normalize_at(std::mem::take(value), &path, depth)?;
    }
    for (name, field) in fields {
        if !data.contains_key(name) {
            if field.required {
                let path = field_path(parent, name);
                return Err(StorageError::Invalid(format!("missing field {path}")));
            }
            if field.nullable {
                data.insert(name.clone(), Value::Null);
            }
        }
    }
    Ok(data)
}

fn field_path(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}.{name}")
    }
}

fn check_depth(path: &str, depth: usize) -> Result<()> {
    if depth >= MAX_CONTAINER_DEPTH {
        return Err(StorageError::Invalid(format!(
            "container nesting limit exceeded at {path}"
        )));
    }
    Ok(())
}

impl Field {
    fn validate_at(&self, path: &str, depth: usize) -> Result<()> {
        self.validate_choices()
            .map_err(|reason| StorageError::Invalid(format!("{path}: {reason}")))?;
        match (self.kind, &self.fields, &self.items) {
            (FieldType::Object, Some(fields), None) => {
                check_depth(path, depth)?;
                validate_fields(fields, depth + 1)
            }
            (FieldType::List, None, Some(items)) if items.required => {
                check_depth(path, depth)?;
                items.validate_at(path, depth + 1)
            }
            (FieldType::Object | FieldType::List, _, _) => Err(StorageError::Invalid(format!(
                "{path}: invalid object or list declaration"
            ))),
            (_, None, None) => Ok(()),
            _ => Err(StorageError::Invalid(format!(
                "{path}: only objects and lists accept nested schemas"
            ))),
        }
    }

    /// Canonicalize one value using this field's declared schema.
    pub fn normalize(&self, value: Value) -> Result<Value> {
        self.normalize_at(value, "", 0)
    }

    fn normalize_at(&self, value: Value, path: &str, depth: usize) -> Result<Value> {
        if value.is_null() && self.nullable {
            return Ok(Value::Null);
        }
        let invalid = || StorageError::Invalid(format!("invalid value for {path}"));
        match (self.kind, value) {
            (FieldType::Object, Value::Object(data)) => {
                check_depth(path, depth)?;
                let fields = self.fields.as_ref().ok_or_else(invalid)?;
                normalize_fields(fields, data, path, depth + 1).map(Value::Object)
            }
            (FieldType::List, Value::Array(values)) => {
                check_depth(path, depth)?;
                if values.len() > MAX_LIST_ITEMS {
                    return Err(StorageError::Invalid(format!("too many items at {path}")));
                }
                let items = self.items.as_ref().ok_or_else(invalid)?;
                values
                    .into_iter()
                    .enumerate()
                    .map(|(index, value)| {
                        items.normalize_at(value, &format!("{path}[{index}]"), depth + 1)
                    })
                    .collect::<Result<Vec<_>>>()
                    .map(Value::Array)
            }
            (FieldType::RecordRef, value) => {
                let reference: SourceRef = serde_json::from_value(value).map_err(|_| invalid())?;
                if reference.instance_id.is_nil()
                    || reference.record_id.is_nil()
                    || !valid_name(&reference.resource)
                {
                    return Err(invalid());
                }
                serde_json::to_value(reference).map_err(|_| invalid())
            }
            (kind, value) => {
                let normalized = kind.normalize(&value).ok_or_else(invalid)?;
                if kind == FieldType::Choice
                    && !self
                        .choices
                        .iter()
                        .any(|choice| normalized.as_str() == Some(choice.id.as_str()))
                {
                    return Err(StorageError::Invalid(format!("invalid choice for {path}")));
                }
                Ok(normalized)
            }
        }
    }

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
#[serde(deny_unknown_fields)]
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

/// Read records in a half-open time range from the account selected by the host.
#[async_trait::async_trait]
pub trait InstantRangeReader: Send + Sync {
    async fn list_by_instant(
        &self,
        resource: &str,
        field: &str,
        range: std::ops::Range<DateTime<Utc>>,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<Page>;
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
