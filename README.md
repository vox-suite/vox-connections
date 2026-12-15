# Vox Connections

Connections lets Vox bring activity from external accounts into the product. Its provider clients fetch records such as Spotify plays, PlayStation playtime, calendar events, and GitHub activity. [Vox Core](https://github.com/vox-suite/vox-core) manages linked credentials and permissions, writes records through scoped storage, and can publish permitted activity to **Timeline**. [Vox Desktop](https://github.com/vox-suite/vox-desktop) is where users link accounts and manage sync.

## Get started from source

With Rust and Cargo installed, run these commands from the repository root:

```sh
cargo check --locked
cargo test --locked
```

This is a Rust library. The tests exercise provider and storage contracts with local fixtures. For a full account-linking or sync test, run [Vox Core](https://github.com/vox-suite/vox-core#get-started-from-source) and configure the provider there.

## How a connector fits into Vox

1. The connector declares its resources, fields, and capabilities. See the [data type specification](docs/data-types.md) for field validation and storage mappings.
2. Core verifies the linked account and grants a storage handle scoped to that account. The connector fetches or imports records through its declared operations.
3. Core uses stable provider keys to reconcile records across runs and can deliver permitted changes to Timeline via a module link.

Spotify imports reported listening history using its playback scope. PlayStation sync reads per-title totals and reported play times for PS5 and PS4. Provider credentials and setup tokens are managed by Core’s credential store, outside the connector’s activity records. See [Core’s connector configuration](https://github.com/vox-suite/vox-core#api-and-connector-configuration) for setup details.

Spotify’s rules on data deletion and model use are documented in the [Spotify Developer Policy](https://developer.spotify.com/policy).
