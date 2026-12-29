# [MONITORING]

`zirbana-monitoring` checks whether addresses answer, compares the results with a service level objective, and tells a receiver when an alert starts and ends.

It needs a nightly Rust toolchain and a Tokio runtime. Call its operations on the cadence your program needs. [Observability](../../../docs/design/observability.md#04-probes_and_alerts) describes how the engine uses them.

```toml
[dependencies]
futures = "0.3"
jiff = "1"
reqwest = "0.13"
zirbana-monitoring = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["storage"] }
```

This function checks a shop each minute, stores the result and sends alerts to a webhook. When you start it again, it continues where it stopped.

```rust
#![feature(default_field_values)]

use std::error::Error;
use std::path::Path;
use std::pin::pin;
use std::time::Duration;

use futures::StreamExt;
use jiff::Timestamp;
use reqwest::Url;
use zirbana_monitoring::alerts::Severity;
use zirbana_monitoring::probes::{ProbeIdentity, Target};
use zirbana_monitoring::storage::lifecycle::{Evaluation, Observation};
use zirbana_monitoring::storage::{Destination, Receiver};
use zirbana_monitoring::{MonitoringStore, Probe, ServiceLevelObjective};

pub async fn watch_shop(endpoint: Url, receiver: Url) -> Result<(), Box<dyn Error>> {
    let (minute, limit) = (Duration::from_secs(60), Duration::from_secs(10));
    let identity = ProbeIdentity { namespace: "shop", environment: "production", name: "storefront", location: "frankfurt" };
    let probe = Probe::new(identity, Target::try_from(endpoint)?, &[], minute)?.timeout(limit);
    let objective = ServiceLevelObjective::new("pages".to_owned(), "0.999".parse()?, 30 * 24 * 60 * minute, minute, ["page=0.02:5m:1h".parse()?])?;
    let store = MonitoringStore::new(Path::new("observations.sqlite3"));
    let destinations = [Destination {
        name: "oncall",
        receiver: Receiver::webhook(receiver, Default::default(), limit)?,
        minimum: Severity::Error,
        limit: const { std::num::NonZeroU32::new(32).unwrap() },
        ..
    }];

    let mut checks = pin!(probe.checks());
    while let Some(check) = checks.next().await {
        store.record_check(&check).await?;
        let now = Timestamp::now();
        let report = store.evaluate(identity, &objective, now, now).await?;
        let rules = report.rules().map(str::to_owned).collect();
        let observations = report.alerts().map(|alert| Observation::from_alert(alert, Severity::Critical)).collect::<Result<_, _>>()?;
        store.observe(&report.definition(), Evaluation { rules, observations, ..Evaluation::default() }, report.through, &destinations).await?;
        let deliveries = store.deliver_to(&report.definition(), &destinations, Timestamp::now()).await?;
        for failure in deliveries.failures {
            eprintln!("{failure}");
        }
    }
    Ok(())
}
```

- `ProbeIdentity` names the history of the probe. Keep it when the address changes
- `0.999` over 30 days with a check each minute allows 43 failed minutes, the error budget
- Rule `page=0.02:5m:1h` fires when the last hour spent over 2% of the error budget and the last 5 minutes fail at that rate too

| [INDEX] | [FEATURE]       | [ADDS]                                                                           |
| :-----: | :-------------- | :------------------------------------------------------------------------------- |
|  [01]   | `probes`        | Network probes and objectives, enabled by default                                |
|  [02]   | `storage`       | SQLite observations, alert history and notification delivery                     |
|  [03]   | `opentelemetry` | `Check::to_batch`, a check as log record for [telemetry](../telemetry/README.md) |
|  [04]   | `schema`        | JSON schemas for alerts, objectives, probe results and delivery status           |

## [01]-[PROBES]

Each check is one attempt over a new connection, without a retry. It passes when the address answers in time:

| [INDEX] | [TARGET]              | [PASSES_WITH]                                                                    |
| :-----: | :-------------------- | :------------------------------------------------------------------------------- |
|  [01]   | `http://`, `https://` | Status from 200 to 226 and the first MiB of the body. `HttpRequest` changes both |
|  [02]   | `tcp://host:port`     | Connection                                                                       |
|  [03]   | `tls://host`          | Handshake with a trusted certificate, on port 443 unless you name another        |

- Names with IPv6 and IPv4 addresses are tried in turn over `tcp://` and `tls://`, 250 ms apart or once one fails, and the first to connect wins
- Redirects are not followed and fail. Event streams pass on their status alone
- Requests go through the proxy in `HTTP_PROXY` or `HTTPS_PROXY`, so the check fails when the proxy does. Loopback addresses skip it
- No alert warns of a certificate that expires soon. `Check` holds the date
- Stored checks keep the kind of a failure and not its message. Log the `Check` if you need it

## [02]-[OBJECTIVES]

`ObjectiveReport::met` is `Some(true)` or `Some(false)` once the missing checks can no longer change the result, and `None` until then. New probes therefore have no result for most of their first window, unless they fail too often before that. Give the objective the interval of the probe, since a shorter one has intervals without a check.

`MonitoringStore` deletes checks after 90 days, and `retain` changes that. `evaluate` refuses a longer window. The file can be the one of a `TelemetryStore`, by its [rules for sharing](../telemetry/README.md#02-store).

## [03]-[ALERTS]

Call `observe` with the rules of a definition, the complete rules whose missing subjects have recovered, and the observations that were available. An undetermined observation keeps its current alert state. Each firing starts one occurrence that keeps its identity until it recovers.

Use one definition name per group of rules. When an evaluation omits a rule, its active occurrences recover. A complete rule also recovers when its subject disappears. `end_observation_subject` recovers and forgets subjects that match a set of attributes. `occurrences` reads the history. `retain_alerts` removes older recoveries once their pending deliveries have settled.

For a large scan of one rule, call `observe_page` with `EvaluationPage::Observed` for each page. Give every source the same definition, rule and `through` timestamp. The first committed observation of each subject wins across pages. Send `EvaluationPage::Complete` after every source finishes. It closes missing subjects in batches and ignores later pages at that timestamp. Repeat `Complete` to resume interrupted cleanup. A newer evaluation supersedes the scan.

Use `silence` to delay firing notifications for matching rules or subjects until a stated time. Use `acknowledge_alert` to record an operator's acknowledgement of one occurrence. Receiver acceptance has its own record.

```rust
use std::collections::BTreeMap;

use jiff::Timestamp;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::storage::StoreError;

pub async fn forget_location(store: &MonitoringStore, definition: &str, location: &str) -> Result<(), StoreError> {
    let subject = BTreeMap::from([("location".to_owned(), location.to_owned())]);
    store.end_observation_subject(definition, &subject, Timestamp::now()).await
}
```

### [03.1]-[THRESHOLDS]

`ThresholdRule` compares measurements with a limit: `Bound::Above`, `Bound::Below`, or `Bound::Absent` for a series that stopped. This function alerts on a queue that a `TelemetryStore` measures. It needs `zirbana-telemetry` with the feature `storage`.

```rust
use std::error::Error;
use std::path::Path;

use jiff::Timestamp;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::alerts::{Severity, ThresholdRule};
use zirbana_monitoring::storage::lifecycle::{Evaluation, Observation};
use zirbana_telemetry::TelemetryStore;
use zirbana_telemetry::storage::Query;

pub async fn judge_queue(file: &Path) -> Result<(), Box<dyn Error>> {
    let now = Timestamp::now();
    let rule = "queue-depth=above:1000:10m:3m".parse::<ThresholdRule>()?;
    let query = Query { metric: Some("queue.depth".to_owned()), since: Some(now.checked_sub(rule.period())?), step: Some("1m".parse()?), ..Query::default() };
    let measured = TelemetryStore::new(file).series(&query, now).await?;
    let store = MonitoringStore::new(file);
    let alerts = store.thresholds("queue", &rule, &measured.records, |sample| sample.value, now).await?;
    let observations = alerts.into_iter().map(|alert| Observation::from_alert(alert, Severity::Warning)).collect::<Result<_, _>>()?;
    let evaluation = Evaluation { rules: [rule.name].into(), observations, ..Evaluation::default() };
    store.observe("queue", evaluation, now, &[]).await?;
    Ok(())
}
```

Rules have a text form, which `Display` writes and `FromStr` reads:

| [INDEX] | [TEXT]                                  | [FIRES_WHEN]                                                           |
| :-----: | :-------------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | `name=above:<limit>:<held>:<fresh-for>` | Samples exceeded the limit for `held`, the last one within `fresh-for` |
|  [02]   | `name=below:<limit>:<held>:<fresh-for>` | Samples were under the limit for `held`, in the same way               |
|  [03]   | `name=absent:<held>`                    | Series had no sample for `held`                                        |

Some settings leave a rule silent or an alert without end:
- Read samples over `ThresholdRule::period`, which is `held` and `fresh_for` together, and with a `step`
- Set `fresh_for` longer than the sample interval. Longer gaps restart the hold, and missing samples leave a firing limit undetermined
- Set `Query::limit` above the number of series, since the others are not judged, and `Bound::Absent` fires for them
- `Bound::Absent` knows the series that `observe` has stored
- Call `end_observation_subject` for a retired series once its samples leave the time you query
- Attributes identify a series, except `deployment.id`, `service.version` and `container.id`, so a new release continues its alert

### [03.2]-[DELIVERY]

`observe` records each transition and queues a notification per destination that meets its minimum severity. Recovery goes to the destinations selected during firing. `deliver_to` sends due notifications for a definition and its slash-delimited descendants. Each pass starts up to `Destination::limit` attempts per receiver and stops starting attempts once its timeout elapses.

Keep a receiver's name and endpoint to resume outstanding deliveries. An endpoint change starts a separate queue. Webhooks and Slack use their URLs, PagerDuty uses its URL and routing key, and mail uses sender and recipient. Restoring a previous endpoint resumes its queue.

| [INDEX] | [RECEIVER] | [DELIVERY]                                                             |
| :-----: | :--------- | :--------------------------------------------------------------------- |
|  [01]   | Webhook    | JSON POST with a stable `Idempotency-Key`                              |
|  [02]   | PagerDuty  | Events API v2 trigger and resolve with the occurrence as `dedup_key`   |
|  [03]   | Slack      | Summary, times, evidence and occurrence ID through an incoming webhook |
|  [04]   | Mail       | Firing and recovery messages through SMTP with stable `Message-ID`     |

Slack messages split at 4,000 characters, with the occurrence ID on every part. If the escaped ID leaves too little room for even one of the message's characters after escaping, `Receiver::send` returns `DeliveryError::Setting` before posting any part. Only acceptance of every part completes delivery. A receiver that saw a partial firing still gets recovery.

- `DeliveryReport::failures` names each failure. Permanent refusals have no retry time
- Lost replies can cause repeats. Recovery follows an accepted or uncertain firing attempt
- `delivery_status` lists deliveries by definition and `deliveries` lists them by occurrence. `endpoint_id` holds the endpoint fingerprint
- `attempts` lists provider receipts, failures and unanswered attempts for one delivery
- `accepted` returns alert identities with a firing receipt in retained history
- Pending notifications retain their occurrences until acceptance, refusal or suppression

### [03.3]-[SLACK_RETRIES]

`deliver_to` records the part it is about to send and how many preceding parts Slack confirmed. If the sender stops or loses the reply, reopen the same store and read `delivery_status`. For example, `completed_parts: 2` and `uncertain_part: Some(3)` mean that Slack may already have posted part 3. Part numbers start at 1.

On the next due attempt, the sender skips the confirmed parts and emits a `tracing` warning before repeating the unconfirmed part. Set `Destination.on_slack_retry` to `Some(&callback)` to receive a `SlackRetry` with the receiver, delivery, occurrence and part in place of the log message.

If Slack refuses a retry, the earlier outcome remains unknown. Once Slack confirms the part, the delivery advances and `attempts` retains each attempt's `uncertain_part` and `resent_part`. If Slack refused the first attempt, the sender can retry that part without a duplicate warning.

After the warning callback returns, the sender renews its claim. If another sender took over, `deliver_to` returns `StoreError::Displaced` before resending. If the claim changed while awaiting a reply, `DeliveryError::Record` keeps the receipt or refusal alongside `StoreError::Displaced`. Read `delivery_status` for the current sender's progress and retry time.

`Receiver::send` sends directly without a store. Use `deliver_to` for progress that survives interruption.
