# [MONITORING]

`zirbana-monitoring` checks whether addresses answer, compares the results with a service level objective, and tells a receiver when an alert starts and ends.

It needs a nightly Rust toolchain and a Tokio runtime. Checks, evaluations and deliveries happen when you call them, and nothing runs in the background. [Observability](../../../docs/design/observability.md#04-probes_and_alerts) describes what the `zirbana` commands do with it.

```toml
[dependencies]
futures = "0.3"
jiff = "1"
reqwest = "0.13"
zirbana-monitoring = { version = "0.0.0", features = ["storage"] }
```

This function checks a shop each minute, stores the result and sends alerts to a webhook. When you start it again, it continues where it stopped.

```rust
use std::error::Error;
use std::path::Path;
use std::pin::pin;
use std::time::Duration;

use futures::StreamExt;
use jiff::Timestamp;
use reqwest::Url;
use zirbana_monitoring::probes::{ProbeIdentity, Target};
use zirbana_monitoring::storage::{Definition, Webhook};
use zirbana_monitoring::{MonitoringStore, Probe, ServiceLevelObjective};

pub async fn watch_shop(endpoint: Url, receiver: Url) -> Result<(), Box<dyn Error>> {
    let (minute, limit) = (Duration::from_secs(60), Duration::from_secs(10));
    let identity = ProbeIdentity { namespace: "shop", environment: "production", name: "storefront", location: "frankfurt" };
    let probe = Probe::new(identity, Target::try_from(endpoint)?, &[], minute)?.timeout(limit);
    let objective = ServiceLevelObjective::new("0.999".parse()?, 30 * 24 * 60 * minute, minute, ["page=0.02:5m:1h".parse()?])?;
    let store = MonitoringStore::new(Path::new("observations.sqlite3"));
    let webhook = Webhook::new(receiver, limit)?;

    let mut checks = pin!(probe.checks());
    while let Some(check) = checks.next().await {
        store.record_check(&check).await?;
        let now = Timestamp::now();
        let report = store.evaluate(identity, &objective, now, now).await?;
        let rules = report.rules().collect::<Vec<_>>();
        let stated = Definition { name: "storefront", rules: &rules, destinations: &["oncall"] };
        store.record_alerts(&stated, report.alerts(), report.through).await?;
        let deliveries = store.deliver("oncall", &webhook).await?;
        for (alert, error) in deliveries.refused.iter().chain(&deliveries.failures) {
            eprintln!("{}: {error}", alert.rule);
        }
    }
    Ok(())
}
```

- `ProbeIdentity` names the history of the probe. Keep it when the address changes
- `0.999` over 30 days with a check each minute allows 43 failed minutes, the error budget
- Rule `page=0.02:5m:1h` fires when the last hour spent over 2% of the error budget and the last 5 minutes fail at that rate too

No feature is on by default. Probes, objectives and rules work without one on results you keep yourself.

| [INDEX] | [FEATURE]       | [ADDS]                                                                           |
| :-----: | :-------------- | :------------------------------------------------------------------------------- |
|  [01]   | `storage`       | `MonitoringStore` in SQLite, webhooks and thresholds on series                   |
|  [02]   | `opentelemetry` | `Check::to_batch`, a check as log record for [telemetry](../telemetry/README.md) |

## [01]-[PROBES]

Each check is one attempt over a new connection, without a retry. It passes when the address answers in time:

| [INDEX] | [TARGET]              | [PASSES_WITH]                                                                    |
| :-----: | :-------------------- | :------------------------------------------------------------------------------- |
|  [01]   | `http://`, `https://` | Status from 200 to 226 and the first MiB of the body. `HttpRequest` changes both |
|  [02]   | `tcp://host:port`     | Connection                                                                       |
|  [03]   | `tls://host`          | Handshake with a trusted certificate, on port 443 unless you name another        |

- Redirects are not followed and fail
- Requests go through the proxy in `HTTP_PROXY` or `HTTPS_PROXY`, so the check fails when the proxy does. Loopback addresses skip it
- No alert warns of a certificate that expires soon. `Check` holds the date
- Stored checks keep the kind of a failure and not its message. Log the `Check` if you need it

## [02]-[OBJECTIVES]

`ObjectiveReport::met` is `Some(true)` or `Some(false)` once the missing checks can no longer change the result, and `None` until then. New probes therefore have no result for most of their first window, unless they fail too often before that. Give the objective the interval of the probe, since a shorter one has intervals without a check.

`MonitoringStore` deletes checks after 90 days, and `retain` changes that. `evaluate` refuses a longer window. The file can be the one of a `TelemetryStore`, by its [rules for sharing](../telemetry/README.md#02-store).

## [03]-[ALERTS]

Alerts start and end only when you call `record_alerts`. When checks or measurements stop, the rule is undecided: no alert starts, and one that fires keeps firing. A probe that died is therefore silent, so watch it by other means.

`Definition` names a group of rules, and must list all of them each time:
- `record_alerts` ends the alerts of rules you left out
- Separate programs need different names for their definitions and rules, or they end each other's alerts
- When you stop evaluating a probe, its alert keeps firing. Call `record_alerts` once without its rule to end it

### [03.1]-[THRESHOLDS]

`ThresholdRule` compares measurements with a limit: `Bound::Above`, `Bound::Below`, or `Bound::Absent` for a series that stopped. This function alerts on a queue that a `TelemetryStore` measures. It needs `zirbana-telemetry` with the feature `storage`.

```rust
use std::error::Error;
use std::path::Path;
use std::time::Duration;

use jiff::Timestamp;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::alerts::{Bound, ThresholdRule};
use zirbana_monitoring::storage::Definition;
use zirbana_telemetry::TelemetryStore;
use zirbana_telemetry::storage::Query;

pub async fn judge_queue(file: &Path) -> Result<(), Box<dyn Error>> {
    let now = Timestamp::now();
    let query = Query { metric: Some("queue.depth".to_owned()), step: Some("1m".parse()?), ..Query::default() };
    let measured = TelemetryStore::new(file).series(&query, now).await?;
    let bound = Bound::Above { limit: 1000.0, fresh_for: Duration::from_secs(180) };
    let rule = ThresholdRule { name: "queue-depth".to_owned(), bound, held: Duration::from_secs(600) };
    let stated = Definition { name: "queue", rules: &["queue-depth"], destinations: &["oncall"] };
    let store = MonitoringStore::new(file);
    let alerts = store.evaluate_series(&stated, &rule, &measured.records, |sample| sample.value, now).await?;
    store.record_alerts(&stated, alerts, now).await?;
    Ok(())
}
```

Some settings leave a rule silent or an alert without end:
- Read samples over more time than `held`, which is how long the limit must be exceeded, and with a `step`
- State a `fresh_for` longer than the time between measurements
- Set `Query::limit` above the number of series, since the others are not judged, and `Bound::Absent` fires for them
- `Bound::Absent` knows only series that `record_alerts` stored before, so one that never reported raises nothing
- `Bound::Absent` with a release ID among the attributes fires for each release you replaced, and does not end

### [03.2]-[DELIVERY]

`deliver` posts notifications as JSON in order. They are stored with the alert, so a program that stops in between sends them with its next `deliver`. Chat services expect a body of their own and need a receiver in between.

| [INDEX] | [ANSWER]                                                           | [NOTIFICATION]                           |
| :-----: | :----------------------------------------------------------------- | :--------------------------------------- |
|  [01]   | 2xx                                                                | Done                                     |
|  [02]   | 400, 413, 422                                                      | In `refused`, never sent again           |
|  [03]   | No answer, a redirect, 401, 403, 404, 405, 410, 429, 502, 503, 504 | Waits with all others of the destination |
|  [04]   | Any other, such as 500                                             | Waits with the later ones of its alert   |

- Receivers can get a notification again, for example after a lost answer. Its header `Idempotency-Key` stays the same
- Notifications wait without an age limit. After a week away, a receiver gets all of that week
- To send them by mail, or to drop them, read them with `pending` and settle each with `acknowledge`
