# [MONITORING]

Uptime probes, service level objectives and burn rate alerts for a Rust program.

```rust
use std::time::Duration;

use reqwest::Url;
use zirbana_monitoring::objectives::{AlertRule, ObjectiveReport};
use zirbana_monitoring::probes::{CheckResult, ProbeIdentity};
use zirbana_monitoring::{Probe, ServiceLevelObjective};

async fn check_shop(endpoint: Url) -> Result<ObjectiveReport, Box<dyn std::error::Error>> {
    let minute = Duration::from_secs(60);
    let identity = ProbeIdentity { namespace: "shop", environment: "production", name: "storefront", location: "frankfurt" };
    let check = Probe::new(identity, endpoint, minute).check().await?;
    let page = AlertRule { budget: 0.02, short: 5 * minute, long: 60 * minute };
    let objective = ServiceLevelObjective::new(0.999, 30 * 24 * 60 * minute, minute, [page])?;
    Ok(objective.evaluate([CheckResult::from(&check)], check.started.checked_add(minute)?))
}
```

- `Probe` uses a fresh connection for each request to measure DNS, TLS and routing
- `Probe::checks` yields one check per interval
- `ServiceLevelObjective::evaluate` counts completed intervals and reports missing evidence separately
- `met` and `firing` are `None` while the results cannot decide them
- Alerts fire when failures in both windows exceed their share of the error budget

## [01]-[FEATURES]

| [INDEX] | [FEATURE]       | [ADDS]                                                                        |
| :-----: | :-------------- | :---------------------------------------------------------------------------- |
|  [01]   | `storage`       | `MonitoringStore` for SQLite alert state and pending notifications            |
|  [02]   | `opentelemetry` | `Check::to_batch` and `CheckResult::from_log` for OpenTelemetry probe records |

`MonitoringStore::record_alert` queues one notification per change between firing and resolved. Send `pending_notification` with its `delivery` as the idempotency key, then acknowledge it.
