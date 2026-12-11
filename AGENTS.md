# Connector module contract

Every connector must declare its resources, operations, schemas, and agent access in a `ModuleSpec`. Register its executable handlers for Core dispatch. Connection and setup UI may configure saved permissions but cannot create executable capabilities.

Vox's single Database module owns the Supabase database connection. Connectors receive scoped storage from Core and must use it for all durable data. Connector code may connect to its external provider over the provider API. It must never open a SQL connection, own a database pool, or bypass the Database module with a direct Supabase data API call. The existing account-store compatibility code is host infrastructure.
