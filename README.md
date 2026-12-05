# Vox Connections storage contract

Vox Connections defines module manifests, field validation, and the Rust interface a module uses to store its records. The contract has no database driver. Core supplies the scoped handle.

Run `cargo check --locked` to verify the library builds. The [data type specification](docs/data-types.md) lists the supported JSON types and their storage mappings.

## Providers

| Connector | Sign-in | Resource |
| --- | --- | --- |
| Spotify | Authorization code with PKCE and the `user-read-recently-played` scope | `spotify/playback` stores the latest window of up to 50 reported plays per sync. Each play uses the linked account, track ID, and `played_at` for its provider key. Track length is metadata. |
| PlayStation | NPSSO exchange using a configured Sony client ID, secret, and registered redirect URI | `playstation/games` stores per-title totals for PS5 and PS4, with optional first and last played timestamps reported by PSN. The connector reads up to 20 pages of 100 titles. |

The host provisions each provider's `manifest()` through Core, grants read and write access to its resource, then passes that `Storage` handle to `sync`. On subsequent syncs it reopens the same instance and uses the account ID verified during linking. Both providers verify the account before writing. Core returns stable record references and saves outbox changes for downstream consumers.

The host keeps Spotify's pending `Authorization` server-side, ties it to the initiating user, and consumes it once. The host stores issued tokens in its credential store and persists rotated refresh tokens before syncing. Provider credentials and NPSSO tokens belong outside the resource tables.

Spotify requires deleting a user's personal data on disconnect and restricts using Spotify Content as model input. A deployed integration needs account disconnect and data removal before enabling Spotify sync. [Spotify Developer Policy](https://developer.spotify.com/policy)
