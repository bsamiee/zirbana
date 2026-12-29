#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

use core::error::Error;

use zirbana_monitoring::alerts::AlertState;
use zirbana_monitoring::probes::ProbeIdentity;

// --- [MODULES] -------------------------------------------------------------------------

mod captures;
mod objectives;
mod probes;
mod storage;
mod thresholds;

// --- [TYPES] ---------------------------------------------------------------------------

type Failure = Box<dyn Error + Send + Sync>;

// --- [FIXTURES] ------------------------------------------------------------------------

const PROBE: ProbeIdentity<'static> = ProbeIdentity { namespace: "shop", environment: "production", name: "cart", location: "external" };

fn decided(fires: impl Fn(bool) -> bool) -> AlertState {
    match [false, true].map(fires) {
        [true, true] => AlertState::Firing,
        [false, false] => AlertState::Clear,
        [true, false] | [false, true] => AlertState::Undetermined,
    }
}
