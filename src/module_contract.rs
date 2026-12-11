use std::collections::BTreeSet;

use serde::Serialize;

use crate::{
    Data, FieldType, Manifest, Receipt, RegisteredFunction, Resource, Result, StorageError,
};

pub const ACTIVITY_SCHEMA: &str = "timeline.activity.v1";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModuleKind {
    Core,
    Connector,
    Module,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModuleSpec {
    pub id: String,
    pub label: &'static str,
    pub description: &'static str,
    pub kind: ModuleKind,
    pub available: bool,
    pub setup: Option<Setup>,
    pub resources: Vec<Resource>,
    pub storage: Vec<StorageAccess>,
    pub functions: &'static [RegisteredFunction],
    pub exports: Vec<Export>,
    pub inputs: Vec<Input>,
    pub slots: Vec<Slot>,
    pub service_access: Vec<ServiceAccess>,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Setup {
    pub kind: &'static str,
    pub field: Option<&'static str>,
    pub label: Option<&'static str>,
    pub accept: Option<&'static str>,
    pub help: Option<&'static str>,
    pub help_url: Option<&'static str>,
    pub help_url_label: Option<&'static str>,
    pub addons: &'static [&'static str],
    pub max_bytes: Option<usize>,
}

impl Setup {
    pub const OAUTH: Self = Self {
        kind: "oauth",
        field: None,
        label: None,
        accept: None,
        help: None,
        help_url: None,
        help_url_label: None,
        addons: &[],
        max_bytes: None,
    };

    pub const fn credential(field: &'static str, label: &'static str) -> Self {
        Self {
            kind: "credential",
            field: Some(field),
            label: Some(label),
            ..Self::OAUTH
        }
    }

    pub const fn import(accept: &'static str, label: &'static str) -> Self {
        Self {
            kind: "import",
            accept: Some(accept),
            label: Some(label),
            max_bytes: Some(16 * 1024 * 1024),
            ..Self::OAUTH
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct ServiceAccess {
    pub target: &'static str,
    pub operation: ServiceOperation,
    pub purpose: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceOperation {
    Invoke,
}

#[derive(Clone, Debug, Serialize)]
pub struct StorageAccess {
    pub resource: String,
    pub read: bool,
    pub write: bool,
    pub delete: bool,
    pub purpose: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct Export {
    pub id: &'static str,
    pub resource: String,
    pub schema: &'static str,
    pub fields: Vec<&'static str>,
    pub purpose: &'static str,
    /// A direct field mapping for the activity schema. Other export schemas define their own adapters.
    #[serde(skip)]
    pub activity: Option<ActivityFields>,
}

/// The source receipt identifies which committed record produced this export.
#[derive(Debug, PartialEq, Eq)]
pub struct ProjectedRecord {
    pub receipt: Receipt,
    pub data: Data,
}

#[derive(Clone, Copy, Debug)]
pub struct ActivityFields {
    pub title: &'static str,
    pub timestamp: &'static str,
}

impl Export {
    /// Convert stored data to the export schema before handing it across a module boundary.
    pub fn project(&self, record: &Data) -> Option<Data> {
        if let Some(fields) = self.activity {
            let title = record.get(fields.title).filter(|value| value.is_string())?;
            let time = record
                .get(fields.timestamp)
                .filter(|value| value.is_string())?;
            let mut projected = Data::from_iter([
                ("title".into(), title.clone()),
                ("occurred_at".into(), time.clone()),
            ]);
            for field in self.fields.iter().copied() {
                if field != fields.title
                    && field != fields.timestamp
                    && let Some(value) = record.get(field).filter(|value| !value.is_null())
                {
                    projected.insert(field.into(), value.clone());
                }
            }
            return Some(projected);
        }
        Some(
            self.fields
                .iter()
                .filter_map(|field| Some(((*field).into(), record.get(*field)?.clone())))
                .collect(),
        )
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Input {
    pub id: &'static str,
    pub schema: &'static str,
    pub purpose: &'static str,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Slot {
    pub id: &'static str,
    pub capacity: u8,
}

impl ModuleSpec {
    pub fn new(
        manifest: Manifest,
        label: &'static str,
        description: &'static str,
        kind: ModuleKind,
    ) -> Self {
        Self {
            id: manifest.module,
            label,
            description,
            kind,
            available: true,
            setup: None,
            resources: manifest.resources,
            storage: Vec::new(),
            functions: &[],
            exports: Vec::new(),
            inputs: Vec::new(),
            slots: Vec::new(),
            service_access: Vec::new(),
        }
    }

    pub fn connector(
        manifest: Manifest,
        label: &'static str,
        description: &'static str,
        setup: Setup,
        activity: Option<(&'static str, ActivityFields)>,
    ) -> Self {
        let mut spec = Self::new(manifest, label, description, ModuleKind::Connector);
        spec.setup = Some(setup);
        spec.storage = spec
            .resources
            .iter()
            .map(|resource| StorageAccess {
                resource: resource.name.clone(),
                read: true,
                write: true,
                delete: false,
                purpose: "Store and retrieve records imported by this connector",
            })
            .collect();
        if let Some((resource, mapping)) = activity {
            spec.exports.push(Export {
                id: "activity",
                resource: resource.into(),
                schema: ACTIVITY_SCHEMA,
                fields: vec![mapping.title, mapping.timestamp],
                purpose: "Show selected activity in the user's Timeline",
                activity: Some(mapping),
            });
        }
        spec
    }

    pub fn manifest(&self) -> Manifest {
        Manifest {
            module: self.id.clone(),
            resources: self.resources.clone(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        let invalid = || StorageError::Invalid("invalid module contract".into());
        self.manifest().validate()?;
        if self.label.trim().is_empty() || self.description.trim().is_empty() {
            return Err(invalid());
        }
        let mut granted = BTreeSet::new();
        for access in &self.storage {
            if !granted.insert(access.resource.as_str())
                || access.purpose.trim().is_empty()
                || !(access.read || access.write || access.delete)
                || !self
                    .resources
                    .iter()
                    .any(|resource| resource.name == access.resource)
            {
                return Err(invalid());
            }
        }
        let mut exports = BTreeSet::new();
        for export in &self.exports {
            let resource = self
                .resources
                .iter()
                .find(|resource| resource.name == export.resource)
                .ok_or_else(invalid)?;
            if export.id.is_empty()
                || export.schema.is_empty()
                || !exports.insert(export.id)
                || export.purpose.trim().is_empty()
                || export.fields.is_empty()
                || !export
                    .fields
                    .iter()
                    .all(|field| resource.fields.contains_key(*field))
                || !self
                    .storage
                    .iter()
                    .any(|grant| grant.resource == export.resource && grant.read)
            {
                return Err(invalid());
            }
            if let Some(mapping) = export.activity
                && (export.schema != ACTIVITY_SCHEMA
                    || !export.fields.contains(&mapping.title)
                    || !export.fields.contains(&mapping.timestamp)
                    || resource.fields.get(mapping.title).map(|field| field.kind)
                        != Some(FieldType::Text)
                    || resource
                        .fields
                        .get(mapping.timestamp)
                        .map(|field| field.kind)
                        != Some(FieldType::Instant))
            {
                return Err(invalid());
            }
        }
        self.validate_functions()?;
        let mut inputs = BTreeSet::new();
        if self.inputs.iter().any(|input| {
            input.id.is_empty()
                || input.schema.is_empty()
                || input.purpose.trim().is_empty()
                || !inputs.insert(input.id)
        }) {
            return Err(invalid());
        }
        let mut slots = BTreeSet::new();
        if self
            .slots
            .iter()
            .any(|slot| slot.id.is_empty() || slot.capacity == 0 || !slots.insert(slot.id))
        {
            return Err(invalid());
        }
        let mut services = BTreeSet::new();
        if self.service_access.iter().any(|access| {
            access.target.is_empty()
                || access.target == self.id
                || access.purpose.trim().is_empty()
                || !services.insert(access.target)
        }) {
            return Err(invalid());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::providers::{devrev, github, google, playstation, spotify, steam, strava, youtube};

    #[test]
    fn every_shipped_connector_declares_valid_scoped_operations() {
        let specs = [
            spotify::module_spec(),
            playstation::module_spec(),
            steam::module_spec(),
            github::module_spec(),
            devrev::module_spec(),
            strava::module_spec(),
            youtube::module_spec(),
            google::Kind::Calendar.module_spec(),
            google::Kind::Gmail.module_spec(),
        ];
        for spec in specs {
            spec.validate()
                .unwrap_or_else(|error| panic!("{}: {error}", spec.id));
            assert!(spec.setup.is_some());
            assert!(
                spec.storage
                    .iter()
                    .all(|access| access.read && access.write && !access.delete)
            );
        }
        let mut malformed = spotify::module_spec();
        malformed.exports[0].fields.push("oauth_token");
        assert!(malformed.validate().is_err());
    }

    #[test]
    fn exports_normalize_schema_without_transferring_private_record_fields() {
        let spec = spotify::module_spec();
        let export = &spec.exports[0];
        let record = serde_json::from_value(serde_json::json!({
            "title": "Example track", "played_at": "2026-12-07T00:00:00Z", "artist": "Private metadata"
        })).unwrap();
        assert_eq!(
            export.project(&record).unwrap(),
            serde_json::from_value::<crate::Data>(serde_json::json!({
                "title": "Example track", "occurred_at": "2026-12-07T00:00:00Z"
            }))
            .unwrap()
        );
        assert!(export.project(&crate::Data::new()).is_none());
    }
}
