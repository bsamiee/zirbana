use std::collections::VecDeque;

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::Mutex;
use zirbana_accounts_tests::{Bytes, Cloud, Reply, Request, reply};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct InTurn(Mutex<VecDeque<(u16, Value)>>);

impl InTurn {
    pub(crate) fn new(answers: impl IntoIterator<Item = (u16, Value)>) -> Self { Self(Mutex::new(answers.into_iter().collect())) }
}

#[async_trait]
impl Cloud for InTurn {
    async fn answer(&self, _: Request<Bytes>) -> Reply {
        let (status, body) = self.0.lock().await.pop_front().unwrap_or((500, Value::Null));
        reply(status.try_into().unwrap_or_default(), if body.is_null() { String::new() } else { body.to_string() })
    }
}
