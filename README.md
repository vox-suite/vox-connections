# Vox Connections storage contract

Vox Connections defines module manifests, field validation, and the Rust interface a module uses to store its records. The contract has no database driver. Core supplies the scoped handle.

Run `cargo test --locked --all-features` here. The `test-support` feature exports a playback fixture that the sibling Core checkout uses to verify the contract with Supabase Postgres.
