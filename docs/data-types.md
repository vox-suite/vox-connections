# Vox data types

This is the backend contract for the values a Vox module declares in a resource. The display and edit columns describe how future clients can use the contract. The current storage implementation supports the 21 rows marked **Implemented**.

## A field has three parts

1. **Value contract.** The type defines what JSON Vox accepts, how it validates and normalizes the value, and how Core stores it. Each resource declaration lists required and nullable fields. Constraints such as bounds and choices belong to the field and run on writes.
2. **Meaning.** A field can declare what its value represents. `occurred_at` and `observed_at` both use `instant`. A recipe can distinguish them and avoid treating when Vox observed a fact as when it happened.
3. **Presentation and editing.** A field can supply a label and declarative hints such as single-line versus multiline, precision, masking, or a suggested picker. The client owns rendering and interaction. The module decides whether a field is user-editable and which operation can change it.

Vox Connections owns the type vocabulary and canonical wire validation. Vox Core owns the Postgres codecs and resource provisioning. A connector declares fields from that vocabulary and can compose them through objects and lists. Device metadata and JSON Schema can be generated from the same declarations. Vox still runs its own validation for formats, units, and references. [JSON Schema validation](https://json-schema.org/draft/2020-12/json-schema-validation)

## Primitive values

| Vox type | JSON example | Postgres | Display later | Edit later |
| --- | --- | --- | --- | --- |
| `text` **Implemented** | `"Miles Davis"` | `text` | Plain text with field-defined wrapping | Single-line or multiline input |
| `boolean` **Implemented** | `true` | `boolean` | On/off or yes/no label | Switch or checkbox. An unset nullable value stays distinct from false. |
| `integer` **Implemented** | `"9223372036854775807"` | `bigint` | Localized whole number | Whole-number input preserving all 64 bits |
| `decimal` **Implemented** | `"12.5"` | `numeric` | Localized exact value with field-defined precision | Decimal input preserving precision. The existing Rust Decimal codec bounds the supported range. |
| `float` **Implemented** | `23.45` | `double precision` | Rounded value with field-defined precision | Numeric input or slider on a bounded field. Accept finite values only. |
| `id` **Implemented** | `"05380986-3884-46ec-a245-899810e1158a"` | `uuid` | Short ID with copy action | Read-only default for generated identity. Validate UUID on editable fields. |
| `instant` **Implemented** | `"2026-12-05T03:00:00Z"` | `timestamptz` | Date and time in an explicitly chosen display zone | Date and time picker with explicit zone interpretation. The wire uses an offset on input and UTC on output, to microsecond precision. |
| `date` **Implemented** | `"2026-12-05"` | `date` | Localized calendar date | Date picker without time-zone conversion |
| `time` **Implemented** | `"08:30:00"` | `time without time zone` | Localized clock time | Clock input without a date or zone |
| `local_datetime` **Implemented** | `"2026-12-05T08:30:00"` | `timestamp without time zone` | Wall-clock date and time | Date and time controls. A separate zone is required to resolve it to an instant. |
| `duration` **Implemented** | `"180000000"` for three minutes | `bigint` in microseconds | Elapsed time in appropriate units | Duration input with unit labels. Calendar-relative offsets use a schedule object. |

The integer and decimal encodings use strings for exact round-trips through JavaScript and other JSON clients. A float is appropriate for approximate measurements. Preserve an original time zone in a separate field when it matters. For recurring local schedules, store local time and an IANA zone. Converting ambiguous or nonexistent wall times requires an explicit policy. [RFC 8259 numbers](https://www.rfc-editor.org/rfc/rfc8259#section-6) · [PostgreSQL numeric types](https://www.postgresql.org/docs/17/datatype-numeric.html) · [PostgreSQL date and time](https://www.postgresql.org/docs/17/datatype-datetime.html)

## Validated text types

These types share the text codec. Each adds a validator and a default interpretation for clients. A label or a widget preference alone stays presentation metadata.

| Vox type | JSON example | Postgres | Display later | Edit later |
| --- | --- | --- | --- | --- |
| `choice` **Implemented** | `"playing"` | `text` | Manifest label or status badge | Select from stable option IDs with human-readable labels |
| `color` **Implemented** | `"#FF8800"` | `text` | sRGB swatch with text or hex value | Color picker with hex input. Start with six-digit RGB and uppercase normalization. |
| `url` **Implemented** | `"https://example.com/track"` | `text` | Safe, descriptive web link | URL input. Limit this type to HTTP(S). |
| `email` **Implemented** | `"listener@example.com"` | `text` | Email text with optional copy action | Email input with syntax validation |
| `phone` **Implemented** | `"+14155550123"` | `text` | Localized number with copy action | Phone input with a country selector. Normalize to E.164 when the region is known. |
| `time_zone` **Implemented** | `"Asia/Kolkata"` | `text` | Zone label and applicable UTC offset when an instant is known | Searchable picker over IANA time-zone identifiers |
| `markdown` **Implemented** | `"## Notes"` | `text` | Sanitized formatted text | Markdown text editor with preview |

A `choice` field declares a nonempty `choices` list of distinct `{id,label}` pairs. A value stores the ID. URL values use HTTP(S) and exclude credentials. Phone inputs must already be in international `+` form. Email and phone validation check syntax.

`provider_key` stays text when a provider assigns an arbitrary identifier. Postal codes and similar values also use text, preserving leading zeroes. Named time zones are validated with the IANA database. [IANA time zones](https://www.iana.org/time-zones)

## Structured values and references

Use one typed `jsonb` column per structured field for the initial implementation. The resource table remains typed and owns its columns. The manifest validates the contents of each structured column. Add a typed projection or a purpose-built index when a concrete query needs one. [PostgreSQL JSON types](https://www.postgresql.org/docs/17/datatype-json.html) · [Supabase spatial queries](https://supabase.com/docs/guides/database/extensions/postgis)

| Vox type | JSON example | Postgres | Display later | Edit later |
| --- | --- | --- | --- | --- |
| `object` **Implemented** | `{"city":"Kolkata","country":"IN"}` | `jsonb` with declared fields | Grouped subfields, each with its own renderer | Nested form generated from the field declarations |
| `list<T>` **Implemented** | `["jazz","ambient"]` | `jsonb` array with one declared item type | Chips, compact rows, or a count | Add, remove, and reorder items. A unique list of choices can use multi-select. |
| `record_ref` **Implemented** | `{"instance_id":"05380986-3884-46ec-a245-899810e1158a","resource":"plays","record_id":"6b6f1198-0c64-41c6-b658-8e88d99fe124"}` | `jsonb` containing the scoped reference | Resolved record title and link with an unavailable state | Authorized record picker where editable. Source references are generated by Core. |
| `asset_ref` | `"05380986-3884-46ec-a245-899810e1158a"` | `uuid` referencing asset metadata. Bytes live in private Supabase Storage. | Thumbnail, playable media, or filename | Attachment picker or upload through the asset service |
| `geo_point` | `{"lat":22.5726,"lon":88.3639}` | `jsonb`. A PostGIS column can support indexed spatial queries when needed. | Coordinates or a map marker | Map picker or coordinate inputs. Validate finite WGS84 latitude and longitude bounds. |
| `money` | `{"amount":"12.5","currency":"USD"}` | `jsonb` with an exact decimal string and currency code | Localized amount and currency | Exact amount plus currency selector. Separate currencies in totals unless a conversion is explicit. |
| `quantity` | `{"value":"2700","unit":"K"}` | `jsonb` with exact decimal string and unit code | Value plus unit | Numeric input with a compatible unit selector, or a bounded control for a fixed unit |
| `json` | `{"vendor":{"raw":true}}` | Bounded `jsonb` | Collapsed inspector if explicitly exposed | Read-only default. An advanced editor can be enabled by the owning module. |

An object declares a closed `fields` map. A list declares its element schema under `items` with `required: true`. The item descriptor can allow null. Vox preserves list order and duplicates. It limits each object to 128 declared fields, each list to 1,024 items, and nesting to 16 containers.

A record reference stores the canonical `instance_id`, `resource`, and `record_id`. A stored pointer can outlive its target. Resolving it requires read permission on the target's own scope.

Use ISO 4217 currency codes and a supported subset of UCUM unit codes. Comparing or converting quantities requires compatible units and dimensions. Resolve record and asset references with the caller's permissions. Private assets use authorized delivery with short-lived URLs where needed. Credentials and device secrets belong in a credential store. [ISO 4217](https://www.iso.org/iso-4217-currency-codes.html) · [UCUM](https://ucum.org/ucum) · [Supabase private asset delivery](https://supabase.com/docs/guides/storage/serving/downloads)

Provider payloads that lack a stable schema can use the bounded `json` type. Typed subfields are the inputs for generated editors, recipes, and measurements. Complex domain shapes such as addresses, calendar windows, or recurrence rules can start as module-defined objects. A new platform type is warranted when several modules need the same validation, storage, or interoperability behavior.

## Common rules

- **Presence.** Required means the key must be present. Nullable means a present key may contain JSON `null`. An omitted optional nullable field normalizes to null. An omitted optional non-nullable field stays absent. Empty string, false, zero, and an empty list are concrete values.
- **Wire validation.** Normalize values in Connections before Core binds them. Reject fields outside the declaration and apply the same validation to nested fields. Bound text length, list and object sizes, and nesting depth. Future generated JSON Schema describes the accepted shape. Core enforces the canonical codecs and domain constraints.
- **Ownership and edits.** Provider-owned fields are read-only by default. A declared module operation can edit provider state when supported. A local note uses a separate user-owned field or resource. The API checks ownership independently of the client’s edit hints.
- **Display.** Locale, display zone, grouping, units, and visible decimal places format the stored value. The client returns a canonical JSON value on edit. Users can see whether a time is exact, observed, or unavailable when a field's meaning carries that distinction.
- **Versioning.** Persist a stable field key and version the resource when its value contract changes. Reject an old writer using an incompatible declaration. Changing an identifier, units, precision, field type, or the meaning used by recipes requires an explicit compatibility decision. Label and layout hints can evolve separately.

## Example module declarations

- A Spotify play uses read-only track `text`, playback `instant` with meaning `occurred_at`, and an optional `duration` for track length. That length describes the track and cannot determine when someone stopped listening.
- A light uses a `color` field for RGB, a fixed-unit `quantity` for color temperature in kelvins, and a bounded percentage for brightness. Those three settings use distinct validators and safe module operations.
- A day-long calendar event uses `date` for its start and end dates. A timed appointment uses resolved start and end `instant` fields plus the original `time_zone` when relevant to scheduling or display.

## Implementation order

1. Preserve the current six codecs and add conformance examples for canonical values and read/write round-trips.
2. Add `float`, `date`, `time`, `local_datetime`, and `duration`, along with the validated text types needed by the first modules. Test calendar dates across zones and keep elapsed and wall-clock behavior distinct.
3. Add typed objects, lists, and references. Add money, quantity, geo points, and assets with a concrete module or query to verify the contract.

Each addition ships with a JSON normalization test, a Postgres round-trip, and tests for invalid inputs. UI renderers, editors, and agent tools follow after the backend contract is stable.
