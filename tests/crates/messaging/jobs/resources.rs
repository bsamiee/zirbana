use core::{assert_matches, error::Error, time::Duration};

use serde::{Deserialize, Serialize};
use sqlx::postgres::PgPoolOptions;
use zirbana_jobs::resources::Sender;
use zirbana_jobs::{JobsError, Mismatch, NewJob};
use zirbana_resources::{Channel, Message, QueueSender, Resource};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Receipt {
    total: f64,
}

impl Message for Receipt {
    const SCHEMA: &'static str = r#"{ "type": "object", "properties": { "total": { "type": "number" } }, "required": ["total"] }"#;
}

const RECEIPTS: Resource<Channel<QueueSender, Receipt>> = Resource::new("shop", "ZIRBANA_RECEIPTS");

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_channel_refuses_what_a_type_lets_through_before_its_database_is_asked() -> Result<(), Box<dyn Error>> {
    let receipts = RECEIPTS.read_from(|name| Some(if name.ends_with("_TLS") { "false" } else { "receipts" }))?;
    let unreachable = PgPoolOptions::new().acquire_timeout(Duration::from_millis(100)).connect_lazy("postgres://127.0.0.1:1/shop")?;
    let refused = receipts.send(&unreachable, &NewJob::new(&Receipt { total: f64::NAN })?).await;
    assert_matches!(refused, Err(JobsError::Mismatch(Mismatch { path, .. })) if path == "/total", "`serde_json` writes a number that is none as `null`");
    let asked = receipts.send(&unreachable, &NewJob::new(&Receipt { total: 0.5 })?).await;
    assert_matches!(asked, Err(JobsError::Store { .. }));
    Ok(())
}
