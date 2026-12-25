# [MONITORING]

`zirbana-monitoring` checks addresses, judges the results against a service level objective and tells a receiver when an alert starts and ends.

It needs a nightly Rust toolchain and a Tokio runtime. Nothing runs in the background: checks, evaluations and deliveries happen when you call them. What the `zirbana` commands do with it stands in [observability](../../../docs/design/observability.md#04-probes_and_alerts).

```toml
[dependencies]
futures = "0.3"
jiff = "1"
reqwest = "0.13"
zirbana-monitoring = { version = "0.0.0", features = ["storage"] }
```

This function checks a shop each minute, stores the result and sends alerts to a webhook. It continues where it stopped when you start it again.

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

Redirects are not followed and fail. Certificates must be trusted by the system or by the roots you pass to `Probe::new`. Requests go through the proxy in `HTTP_PROXY` or `HTTPS_PROXY` unless the address is loopback, so such a check judges the proxy as well.

- `Failure::kind` is the HTTP status, or one of `timeout`, `dns`, `connect`, `tls`, `request` and `body`
- Checks can take as long as their interval. `Probe::timeout` can only shorten that
- `Probe::checks` yields one check for each interval while you poll it. Intervals in which you did not are skipped
- `Check` tells when the certificate it received expires. Compare that date yourself or pass it to `ThresholdRule::evaluate`
- Stored checks hold time, duration, kind of failure and expiry of the certificate. Log the `Check` to keep the message

`ProbeIdentity` names the history of a probe without its address, so a new address continues it. Probes with the same identity share one history.

## [02]-[OBJECTIVES]

`ServiceLevelObjective` divides its window into intervals, and counts each one as available, failed or unobserved. Intervals fail when any check in them failed. Checks count once their interval is over. Use the interval of the probe, since a shorter one leaves intervals unobserved.

Its error budget is the number of intervals that can fail: 43 of 43,200 at 99.9% over 30 days with a check each minute. `ObjectiveReport::met` compares both:

| [INDEX] | [MET]         | [CONDITION]                                             |
| :-----: | :------------ | :------------------------------------------------------ |
|  [01]   | `Some(true)`  | Failed and unobserved intervals together fit the budget |
|  [02]   | `Some(false)` | Failed intervals alone exceed it                        |
|  [03]   | `None`        | Unobserved intervals can change the result              |

New probes therefore stay undetermined until their checks fill almost the whole window, unless they miss the objective before. `ObjectiveReport::availability` is the share among observed intervals and exists from the first one.

`MonitoringStore` keeps checks for 90 days, and those since a firing alert began until it ends. `retain` changes the period, and the next check deletes what is older. `evaluate` refuses a window longer than that period. The file can be the one of a `TelemetryStore`, whose [rules for sharing](../telemetry/README.md#02-store) apply.

## [03]-[ALERTS]

Rules decide `firing` as true, false or `None`. `record_alerts` stores the decision, and queues a notification for each destination that was last told something else. `None` changes nothing, so an alert whose evidence runs out keeps firing. Between your calls nothing starts or ends.

### [03.1]-[BURN_RATES]

`page=0.02:5m:1h` is a `BurnRateRule` named `page`. It fires when failures of the last hour exceed 2% of the error budget and the last 5 minutes fail at that rate too. It ends when either window is back within its share, even if its unobserved intervals had failed. When the probe stops, the rule is undecided and no alert fires. `ServiceLevelObjective::new` refuses a rule that could never fire.

### [03.2]-[THRESHOLDS]

`ThresholdRule` compares numbers with a limit: `Bound::Above`, `Bound::Below`, or `Bound::Absent` for a series that stopped. This function alerts on a queue that a `TelemetryStore` measures. It needs `zirbana-telemetry` with the feature `storage`.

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

- `held` is the time between the first and latest sample of an unbroken breach. Zero fires on one sample
- Read samples over more than `held` and with a `step`. Otherwise the rule cannot see how long the breach lasts and stays undecided
- When the latest sample is older than `fresh_for`, the rule is undecided. State more than the interval between samples
- Set `Query::limit` above the number of series. Series in `Page::omitted` are not judged, and count as absent if they were seen before
- `Bound::Absent` knows a series once `record_alerts` stored it. One that never reported raises nothing
- All attributes of a series identify it. With a release ID among them, `Bound::Absent` fires for each release you replaced and does not end by itself

### [03.3]-[DEFINITIONS]

Rule name and subject identify an alert, where the subject is a probe or a series. A new target, window, limit or webhook address continues it. `Definition` names a group of rules that you evaluate together. It has to list all of them each time, because `record_alerts` ends the alerts of its rules that are missing.

- Programs that evaluate one probe separately need different names for their definitions and for their rules
- With one definition name and different rules, they end each other's alerts at every run
- With one rule name in both definitions, they overwrite each other's alert
- Alerts on a probe or series you no longer evaluate keep firing. To end them, call `record_alerts` once without their rule
- Destinations added during an incident are told that the alert fires
- Destinations you removed during it are told only how it ends, if you still call `deliver` for them

### [03.4]-[DELIVERY]

`deliver` posts what a destination is owed as JSON, in order: `delivery`, `alert`, `firing`, `since`, `through` and `evidence`. `since` is the evaluation that raised the alert, and not the first failed check. The queue is stored with the alert, so a program that stops in between sends the notification with its next `deliver`.

| [INDEX] | [ANSWER]                                                           | [NOTIFICATION]                           |
| :-----: | :----------------------------------------------------------------- | :--------------------------------------- |
|  [01]   | 2xx                                                                | Done                                     |
|  [02]   | 400, 413, 422                                                      | In `refused`, never sent again           |
|  [03]   | No answer, a redirect, 401, 403, 404, 405, 410, 429, 502, 503, 504 | Waits with all others of the destination |
|  [04]   | Any other, such as 500                                             | Waits with the later ones of its alert   |

Receivers get a notification again after a lost answer, a program that stopped before it recorded the answer, or overlapping calls of `deliver`. Its `delivery` stays the same and is also the header `Idempotency-Key`, so that the receiver can drop the copy.

Notifications wait without an age limit. After a week away, a receiver gets the start and end of each alert of that week. To drop them, or to send them by mail or with a signature, read them with `pending` and settle each with `acknowledge`, which also settles the earlier ones of its alert.
