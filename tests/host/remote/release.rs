use core::error::Error;
use core::mem;
use std::io;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use http::{Method, Uri};
use serde_json::{Value, json};
use zirbana_faults::Line;

use crate::support::machine::Machine;

// --- [MODULES] -------------------------------------------------------------------------

mod rollback;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Trial {
    pub(super) machine: Machine,
    writes: Arc<Mutex<Vec<(Method, Uri)>>>,
}

impl Trial {
    pub(super) async fn start(case: &str, apps: &Value) -> Result<Self, Box<dyn Error>> {
        let machine = Machine::start(case).await?;
        machine.define(apps, &placement())?;
        let trial = Self { machine, writes: Arc::default() };
        trial.recording()?;
        Ok(trial)
    }

    pub(super) fn recording(&self) -> io::Result<()> {
        let writes = Arc::clone(&self.writes);
        self.machine.through(&Arc::new(Line::intact()), move |method, uri| {
            if !matches!(*method, Method::GET | Method::HEAD) && !uri.path().split('/').any(|part| part == "exec") {
                writes.lock().push((method.clone(), uri.clone()));
            }
            false
        })
    }

    pub(super) fn written(&self) -> Vec<(Method, Uri)> { mem::take(&mut *self.writes.lock()) }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn placement() -> Value { json!({ "place": [{ "workload": "app:web/process:serve", "on": "machine:web", "replicas": 2 }] }) }
