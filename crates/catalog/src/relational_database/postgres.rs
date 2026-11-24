//! PostgreSQL, the default member of its category.
//!
//! The `machine` form: its image in a container with a volume.

/// Extensions PostgreSQL 19 cannot install, each refused at planning by name (DESIGN 06.6).
pub const UNINSTALLABLE: [&str; 2] = ["timescaledb", "pg_search"];
