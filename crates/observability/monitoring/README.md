# zirbana-monitoring

Uptime probes, service level objectives and burn rate alerts for a Rust program.

```rust
use std::time::Duration;

use reqwest::Url;
use zirbana_monitoring::objectives::AlertRule;
use zirbana_monitoring::probes::{CheckResult, ProbeIdentity};
use zirbana_monitoring::{Probe, ServiceLevelObjective};

async fn check_shop(endpoint: Url) -> Result<bool, Box<dyn std::error::Error>> {
    let minute = Duration::from_secs(60);
    let identity = ProbeIdentity { namespace: "shop", environment: "production", name: "storefront", location: "frankfurt" };
    let check = Probe::new(identity, endpoint, minute).check().await?;
    if let Some(failure) = &check.failure {
        eprintln!("{} failed with {failure}: {check}", check.endpoint);
    }

    let page = AlertRule { budget: 0.02, short: 5 * minute, long: 60 * minute };
    let objective = ServiceLevelObjective::new(0.999, 30 * 24 * 60 * minute, minute, [page])?;
    let report = objective.evaluate([CheckResult::from(&check)], check.observed);
    Ok(report.alerts.iter().any(|alert| alert.firing == Some(true)))
}
```

- `Probe` checks an HTTP endpoint with a fresh connection each time, so DNS, TLS and routing are measured too
- `Probe::checks` yields one check per interval
- `ServiceLevelObjective::evaluate` counts intervals without a result apart from failures
- `met` and `firing` are `None` while the results cannot decide them
- Alerts fire when both their windows consume their share of the error budget

## [01]-[FEATURES]

| [INDEX] | [FEATURE]       | [ADDS]                                                                           |
| :-----: | :-------------- | :------------------------------------------------------------------------------- |
|  [01]   | `storage`       | `MonitoringStore`, a SQLite file of check results, alert state and notifications |
|  [02]   | `opentelemetry` | `Check::to_batch`, a check as an OpenTelemetry log record                        |

`MonitoringStore::record_alert` queues one notification per change between firing and resolved. Send `pending_notification` with its `delivery` as the idempotency key, then acknowledge it.
