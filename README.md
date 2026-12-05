# Vox Connections storage contract

Vox Connections defines module manifests, field validation, and the Rust interface a module uses to store its records. The contract has no database driver. Core supplies the scoped handle.

Run `cargo check --locked` to verify the library builds. The [data type specification](docs/data-types.md) lists the supported JSON types and their storage mappings.
