#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

use core::error::Error;

use zirbana_monitoring::probes::ProbeIdentity;

// --- [MODULES] -------------------------------------------------------------------------

mod alerts;
mod objectives;
mod probes;
mod storage;

// --- [TYPES] ---------------------------------------------------------------------------

type Failure = Box<dyn Error + Send + Sync>;

// --- [FIXTURES] ------------------------------------------------------------------------

const PROBE: ProbeIdentity<'static> = ProbeIdentity { namespace: "shop", environment: "production", name: "cart", location: "external" };
