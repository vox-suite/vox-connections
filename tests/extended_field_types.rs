use serde_json::{Value, json};
use vox_connections::{Resource, StorageError};

fn example_resource() -> Value {
    json!({
        "name": "examples", "version": 1, "provider_keys": false,
        "fields": {
            "measurement": {"type": "float", "required": true, "nullable": false},
            "day": {"type": "date", "required": true, "nullable": false},
            "clock": {"type": "time", "required": true, "nullable": false},
            "wall_time": {"type": "local_datetime", "required": true, "nullable": false},
            "elapsed": {"type": "duration", "required": true, "nullable": false},
            "state": {
                "type": "choice", "required": true, "nullable": false,
                "choices": [{"id": "now-playing", "label": "Now playing"}, {"id": "paused", "label": "Paused"}]
            },
            "color": {"type": "color", "required": true, "nullable": false},
            "link": {"type": "url", "required": true, "nullable": false},
            "email": {"type": "email", "required": true, "nullable": false},
            "phone": {"type": "phone", "required": true, "nullable": false},
            "zone": {"type": "time_zone", "required": true, "nullable": false},
            "notes": {"type": "markdown", "required": true, "nullable": false}
        }
    })
}

fn example_data() -> Value {
    json!({
        "measurement": 23.45,
        "day": "2024-02-29",
        "clock": "08:30:00.12",
        "wall_time": "2026-11-01T01:30:00.123456",
        "elapsed": "-0180000000",
        "state": "now-playing",
        "color": "#ff8800",
        "link": "HTTPS://EXAMPLE.COM/track",
        "email": "Listener@example.com",
        "phone": "+14155550123",
        "zone": "Asia/Kolkata",
        "notes": "## Notes\n**Opening track**"
    })
}

#[test]
fn next_types_round_trip_through_json_and_normalize() {
    let declaration = example_resource();
    let resource = serde_json::from_value::<Resource>(declaration.clone()).unwrap();
    resource.validate().unwrap();
    assert_eq!(serde_json::to_value(&resource).unwrap(), declaration);

    let input = example_data();
    let mut canonical = input.clone();
    canonical["clock"] = json!("08:30:00.120");
    canonical["elapsed"] = json!("-180000000");
    canonical["color"] = json!("#FF8800");
    canonical["link"] = json!("https://example.com/track");

    let normalized = resource
        .normalize(input.as_object().unwrap().clone())
        .unwrap();
    assert_eq!(json!(normalized), canonical);
    let decoded = serde_json::from_str(&serde_json::to_string(&normalized).unwrap()).unwrap();
    assert_eq!(resource.normalize(decoded).unwrap(), normalized);
}

#[test]
fn rejects_lossy_temporal_values_and_invalid_declared_text() {
    let resource = serde_json::from_value::<Resource>(example_resource()).unwrap();
    for (field, invalid) in [
        ("measurement", json!("23.45")),
        ("measurement", json!(null)),
        ("day", json!("1900-02-29")),
        ("day", json!("2026-02-30")),
        ("day", json!("2026-2-05")),
        ("day", json!("0000-01-01")),
        ("clock", json!("08:30")),
        ("clock", json!("24:00:00")),
        ("clock", json!("23:59:60")),
        ("clock", json!("08:30:00Z")),
        ("clock", json!("08:30:00.1234567")),
        ("wall_time", json!("2026-11-01T01:30:00-04:00")),
        ("wall_time", json!("2026-11-01 01:30:00")),
        ("wall_time", json!("0000-01-01T01:30:00")),
        ("elapsed", json!("PT3M")),
        ("elapsed", json!(180000000)),
        ("elapsed", json!("9223372036854775808")),
        ("state", json!("Now playing")),
        ("color", json!("#F80")),
        ("color", json!("#FF8800FF")),
        ("link", json!("javascript:alert(1)")),
        ("link", json!("https:example.com")),
        ("link", json!("https://user:password@example.com/")),
        ("email", json!("name@example")),
        ("email", json!("Listener <listener@example.com>")),
        ("phone", json!("415-555-0123")),
        ("phone", json!("+01234567")),
        ("phone", json!("+1234567890123456")),
        ("zone", json!("+05:30")),
        ("zone", json!("Asia/Missing")),
        ("notes", json!("bad\u{0}note")),
    ] {
        let mut data = example_data();
        data[field] = invalid.clone();
        assert!(
            matches!(
                resource.normalize(data.as_object().unwrap().clone()),
                Err(StorageError::Invalid(_))
            ),
            "{field} accepted {invalid}",
        );
    }
}

#[test]
fn choice_ids_and_labels_are_validated_at_declaration() {
    let definition = example_resource();
    for options in [
        json!([]),
        json!([{"id":"paused","label":"Paused"}, {"id":"paused","label":"Duplicate"}]),
        json!([{"id":" ","label":"Blank ID"}]),
        json!([{"id":"paused","label":" "}]),
    ] {
        let mut declaration = definition.clone();
        declaration["fields"]["state"]["choices"] = options;
        assert!(
            serde_json::from_value::<Resource>(declaration)
                .unwrap()
                .validate()
                .is_err()
        );
    }
    let mut declaration = definition;
    declaration["fields"]["color"]["choices"] = json!([{"id":"red","label":"Red"}]);
    assert!(
        serde_json::from_value::<Resource>(declaration)
            .unwrap()
            .validate()
            .is_err()
    );
}
