# [MONITORING]

Uptime probes, service level objectives and alerts for a Rust program.

```rust
use std::error::Error;
use std::path::Path;
use std::time::Duration;

use jiff::Timestamp;
use reqwest::Url;
use zirbana_monitoring::probes::{ProbeIdentity, Target};
use zirbana_monitoring::storage::Webhook;
use zirbana_monitoring::{MonitoringStore, Probe, ServiceLevelObjective};

async fn watch_shop(endpoint: Url, receiver: Url) -> Result<(), Box<dyn Error>> {
    let minute = Duration::from_secs(60);
    let identity = ProbeIdentity { namespace: "shop", environment: "production", name: "storefront", location: "frankfurt" };
    let store = MonitoringStore::new(Path::new("observations.sqlite3"));
    let probe = Probe::new(identity, Target::try_from(endpoint)?, &[], minute)?;
    store.record_check(&probe.check().await).await?;

    let objective = ServiceLevelObjective::new(0.999, 30 * 24 * 60 * minute, minute, ["page=0.02:5m:1h".parse()?])?;
    let now = Timestamp::now();
    let report = store.evaluate(identity, &objective, now, now).await?;
    println!("{report}");

    let rules = report.rules().collect::<Vec<_>>();
    store.record_alerts("storefront", &rules, report.alerts(), &["oncall"], now).await?;
    let deliveries = store.deliver("oncall", &Webhook::new(receiver, Duration::from_secs(10))?).await?;
    deliveries.failures.iter().for_each(|(alert, error)| eprintln!("{} is still pending: {error}", alert.rule));
    Ok(())
}
```

## [01]-[PROBES]

- `Target` reads `http://`, `https://`, `tcp://host:port` and `tls://host:port`. TLS uses port 443 when none is given
- Each check opens a new connection and completes a full TLS handshake, so a renewed certificate shows on the next check
- Checks report when the certificate they received expires
- `Probe::checks` yields one check per interval

## [02]-[OBJECTIVES]

- `ServiceLevelObjective::evaluate` counts completed intervals and reports missing evidence separately
- `met` and `firing` are `None` while the results cannot decide them
- Burn rate rules fire when failures in both windows exceed their share of the error budget
- `MonitoringStore` keeps checks for 90 days, apart from telemetry in the same file. `retain` changes the period
- Checks a firing alert covers stay until it ends
- Objectives with a window longer than that period are refused

## [03]-[ALERTS]

Rule name and subject identify an alert. Subjects are a probe or a metric series. Changing a target, window, budget or webhook address continues the same alert.

- `record_alerts` queues a notification for each destination whose last one no longer holds
- Destinations added during an incident learn that it is firing. Destinations removed during it still learn that it ended
- Callers name each destination, and the store never holds its address
- Undecided evidence leaves an alert as it was
- Callers name the definition that states the rules, and all rules it states now
- Alerts whose rule left the definition end with the next `record_alerts`. Without rules, all alerts of that definition end
- `deliver` posts notifications in order with `delivery` as the `Idempotency-Key`. Failed ones stay pending
- `pending` and `acknowledge` serve any other transport. Acknowledging a notification settles the earlier ones of its alert
- `BurnRateRule` alerts on how fast an objective spends its error budget
- `ThresholdRule` alerts on numbers that stay above or below a bound, or on their absence
- `evaluate_series` reads the value or rate of a `zirbana-telemetry` series. `evaluate` reads any samples, such as days left on a certificate

## [04]-[FEATURES]

| [INDEX] | [FEATURE]       | [ADDS]                                                                        |
| :-----: | :-------------- | :---------------------------------------------------------------------------- |
|  [01]   | `storage`       | `MonitoringStore` in SQLite, webhook delivery and thresholds on metric series |
|  [02]   | `opentelemetry` | `Check::to_batch`, which exports a check as an OpenTelemetry log record       |
