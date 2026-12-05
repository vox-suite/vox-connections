use serde_json::json;
use uuid::Uuid;

use crate::{Create, Data, Field, FieldType, Manifest, Receipt, Resource, Result, Storage};

pub fn playback_manifest() -> Manifest {
    Manifest {
        module: "spotify".into(),
        resources: vec![Resource {
            name: "plays".into(),
            version: 1,
            provider_keys: true,
            fields: [
                (
                    "title".into(),
                    Field {
                        kind: FieldType::Text,
                        required: true,
                        nullable: false,
                        meaning: None,
                        choices: Vec::new(),
                    },
                ),
                (
                    "played_at".into(),
                    Field {
                        kind: FieldType::Instant,
                        required: true,
                        nullable: false,
                        meaning: Some("occurred_at".into()),
                        choices: Vec::new(),
                    },
                ),
            ]
            .into(),
        }],
    }
}

pub fn playback_data(title: &str) -> Data {
    json!({"title": title, "played_at": "2026-12-05T03:00:00Z"})
        .as_object()
        .expect("fixture data is an object")
        .clone()
}

pub async fn create_playback(
    storage: &dyn Storage,
    operation_id: Uuid,
    title: &str,
) -> Result<Receipt> {
    storage
        .create(
            "plays",
            Create {
                operation_id,
                schema_version: 1,
                data: playback_data(title),
            },
        )
        .await
}
