use std::collections::BTreeMap;

use serde_json::json;
use vox_connections::{Field, FieldType, Manifest, Resource, StorageError};

fn field(kind: FieldType, required: bool, nullable: bool) -> Field {
    Field {
        kind,
        required,
        nullable,
        meaning: None,
        choices: Vec::new(),
    }
}

fn resource() -> Resource {
    Resource {
        name: "plays".into(),
        version: 1,
        provider_keys: true,
        fields: BTreeMap::from([
            ("title".into(), field(FieldType::Text, true, false)),
            ("played_at".into(), field(FieldType::Instant, true, false)),
            ("count".into(), field(FieldType::Integer, true, false)),
            ("price".into(), field(FieldType::Decimal, false, true)),
        ]),
    }
}

#[test]
fn manifests_round_trip_and_support_modules_without_storage() {
    let mut manifest = Manifest {
        module: "spotify".into(),
        resources: vec![resource()],
    };
    manifest.validate().unwrap();
    let encoded = serde_json::to_value(&manifest).unwrap();
    assert_eq!(
        encoded["resources"][0]["fields"]["played_at"]["type"],
        "instant"
    );
    assert_eq!(
        serde_json::from_value::<Manifest>(encoded).unwrap(),
        manifest
    );
    manifest.resources.clear();
    manifest.validate().unwrap();
}

#[test]
fn validates_shape_and_normalizes_values_before_storage() {
    let resource = resource();
    let data = json!({"title":"Song","played_at":"2026-12-05T08:30:00+05:30","count":"9223372036854775807","price":"5.1200"});
    let result = resource
        .normalize(data.as_object().unwrap().clone())
        .unwrap();
    assert_eq!(result["played_at"], "2026-12-05T03:00:00Z");
    assert_eq!(result["price"], "5.12");
    assert_eq!(result["count"], "9223372036854775807");
    for invalid in [
        json!({"title":"Song","played_at":"2026-12-05T08:30:00","count":"1"}),
        json!({"title":"Song","played_at":"2026-12-05T08:30:00Z","count":1}),
        json!({"title":null,"played_at":"2026-12-05T08:30:00Z","count":"1"}),
        json!({"title":"Song","played_at":"2026-12-05T08:30:00Z","count":"1","other":true}),
        json!({"played_at":"2026-12-05T08:30:00Z","count":"1"}),
        json!({"title":"Song","played_at":"2026-12-05T08:30:00.0000001Z","count":"1"}),
    ] {
        assert!(matches!(
            resource.normalize(invalid.as_object().unwrap().clone()),
            Err(StorageError::Invalid(_))
        ));
    }
}

#[test]
fn rejects_duplicate_and_reserved_sql_identifiers() {
    let mut manifest = Manifest {
        module: "spotify".into(),
        resources: vec![resource(), resource()],
    };
    assert!(manifest.validate().is_err());
    manifest.resources.pop();
    manifest.resources[0]
        .fields
        .insert("tenant_id".into(), field(FieldType::Text, false, true));
    assert!(manifest.validate().is_err());
}
