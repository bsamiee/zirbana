use core::time::Duration;

// --- [MODULES] -------------------------------------------------------------------------

mod host;
mod instances;

// --- [FIXTURES] ------------------------------------------------------------------------

const LIMIT: Duration = Duration::from_secs(10);

const RUNNING: &str = r#"{"status":{"running":true}}"#;
