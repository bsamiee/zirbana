# [MONITORING]

`zirbana-monitoring` checks whether addresses answer, compares the results with a service level objective, judges stored metrics by limits, and tells receivers when an alert starts and ends.

It needs a nightly Rust toolchain and a Tokio runtime. Call its operations on the cadence your program needs. [Observability](../../../docs/design/observability.md#04-probes_and_alerts) describes how the engine uses them.

```toml
[dependencies]
futures = "0.3"
jiff = "1"
reqwest = "0.13"
tokio = { version = "1", features = ["macros"] }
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
use zirbana_monitoring::storage::{Destination, Receiver};
use zirbana_monitoring::{MonitoringStore, Probe, ServiceLevelObjective};

pub async fn watch_shop(endpoint: Url, receiver: Url) -> Result<(), Box<dyn Error>> {
    let (minute, limit) = (Duration::from_secs(60), Duration::from_secs(10));
    let identity = ProbeIdentity { namespace: "shop", environment: "production", name: "storefront", location: "frankfurt" };
    let probe = Probe::new(identity, Target::try_from(endpoint)?, &[], minute)?.timeout(limit);
    let objective = ServiceLevelObjective::new("pages".to_owned(), "0.999".parse()?, 30 * 24 * 60 * minute, minute, ["page=0.02:5m:1h".parse()?])?;
    let store = MonitoringStore::new(Path::new("observations.sqlite3"));
    let destinations = [Destination { name: "oncall", receiver: Receiver::webhook(receiver, Default::default(), limit)?, minimum: Severity::Warning, .. }];

    let checking = async {
        let mut checks = pin!(probe.checks());
        while let Some(check) = checks.next().await {
            store.record_check(&check).await?;
            let now = Timestamp::now();
            let report = store.evaluate(identity, &objective, now, now).await?;
            store.observe(&report.definition(), &report.evaluation(), now, &destinations).await?;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    let delivering = store.deliver_when_due("shop", &destinations[0]).for_each(async |report| match report {
        Ok(report) => report.failures.iter().for_each(|failure| eprintln!("{failure}")),
        Err(error) => eprintln!("{error}"),
    });
    tokio::select! {
        checked = checking => checked,
        () = delivering => Ok(()),
    }
}
```

- `ProbeIdentity` names the history of the probe. Keep it when the address changes
- `0.999` over 30 days with a check each minute allows 43 failed minutes, the error budget
- Rule `page=0.02:5m:1h` fires when the last hour spent over 2% of the error budget and the last 5 minutes fail at that rate too

| [INDEX] | [FEATURE] | [ADDS]                                                                          |
| :-----: | :-------- | :------------------------------------------------------------------------------ |
|  [01]   | `probes`  | Network probes and objectives, enabled by default                               |
|  [02]   | `storage` | SQLite observations, limits on metrics, alert history and notification delivery |
|  [03]   | `schema`  | JSON schemas for alerts, objectives, probe results and delivery status          |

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
- Stored checks keep the `FailureKind` and not the message of a failure. Log the `Check` if you need it

## [02]-[OBJECTIVES]

`ObjectiveReport::state` is `Firing` once failures have spent the whole error budget, `Clear` once the missing checks can no longer spend it, and `Undetermined` until then. New probes therefore have no result for most of their first window, unless they fail too often before that. Give the objective the interval of the probe, since a shorter one has intervals without a check.

`MonitoringStore` deletes checks after 90 days, and `retain_checks` changes that. `evaluate` refuses a longer window. The file can be the one of a `TelemetryStore`, by its [rules for sharing](../telemetry/README.md#04-store).

## [03]-[ALERTS]

Each rule judges a subject and gives an `AlertState`. The states are ordered `Clear`, `Undetermined`, `Firing`, so `min` combines conditions that must all hold and `max` those of which one is enough.

Call `observe` with an `Evaluation`: the rules of a definition, their alerts and how much of the subjects it covered. Each firing alert starts one occurrence, which keeps its ID until it recovers.

| [INDEX] | [COVERAGE]  | [OPEN_ALERTS_THE_EVALUATION_LEAVES_OUT]                                                      |
| :-----: | :---------- | :------------------------------------------------------------------------------------------- |
|  [01]   | `Except`    | Recover, as their subject is gone. Those of the subjects it lists, unread, turn undetermined |
|  [02]   | `Continued` | Stay, as more evaluations at this time follow                                                |

- Without a stated coverage, an evaluation read every subject: `Except` with an empty list
- Use one definition name per group of rules. Open alerts of a rule that the evaluation no longer names recover
- Send the pages of a large scan as `Continued` with one definition and time, then the last one as `Except`. The first alert per subject wins
- Evaluations at a later time supersede a scan
- `end_subject` recovers and forgets the subjects with a set of attributes, such as those of a removed machine
- `retain_definitions` does the same for definitions below a parent that are no longer in use
- `history` reads alerts with their deliveries and the active silences
- Recovered alerts leave after 90 days once their deliveries have settled. `retain_alerts` changes that
- `silence` delays firing notifications for matching rules or subjects until a stated time. `acknowledge_alert` ends them for one occurrence

### [03.1]-[THRESHOLDS]

`evaluate_metric` compares a metric of a `TelemetryStore` with a limit and returns one alert per series. This function alerts on a queue.

```toml
[dependencies]
zirbana-telemetry = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["storage"] }
```

```rust
#![feature(default_field_values)]

use std::error::Error;
use std::path::Path;

use jiff::Timestamp;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::alerts::{Coverage, Evaluation};
use zirbana_monitoring::storage::MetricRule;
use zirbana_telemetry::{ServiceIdentity, TelemetryStore};

pub async fn judge_queue(file: &Path) -> Result<(), Box<dyn Error>> {
    let now = Timestamp::now();
    let (telemetry, store) = (TelemetryStore::new(file), MonitoringStore::new(file));
    let metric = MetricRule { rule: "queue-depth=above:1000:10m:3m".parse()?, metric: "queue.depth".to_owned(), .. };
    let alerts = store.evaluate_metric("queue", &metric, &telemetry, &ServiceIdentity::default(), now, now).await?;
    store.observe("queue", &Evaluation { rules: [metric.rule.name].into(), alerts, coverage: Coverage::default() }, now, &[]).await?;
    Ok(())
}
```

`ServiceIdentity` selects the services whose series are judged. `MetricRule::reading` judges a counter by its `Rate` per second or its `Increase` over a period in place of its value, and `except` leaves out series with a label.

Rules have a text form, which `Display` writes and `FromStr` reads. It has no severity and reads as a warning.

| [INDEX] | [TEXT]                                  | [FIRES_WHEN]                                                           |
| :-----: | :-------------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | `name=above:<limit>:<held>:<fresh-for>` | Samples exceeded the limit for `held`, the last one within `fresh-for` |
|  [02]   | `name=below:<limit>:<held>:<fresh-for>` | Samples were under the limit for `held`, in the same way               |
|  [03]   | `name=absent:<held>`                    | Series had no sample for `held`                                        |
|  [04]   | `name=<budget>:<short>:<long>`          | Both windows of an objective spend that share of its error budget      |

- Set `fresh-for` longer than the sample interval. Longer gaps restart the hold, and missing samples leave a firing limit undetermined
- `absent` knows the series that `observe` has stored. Call `end_subject` for a series that was retired
- Attributes identify a series, except `deployment.id`, `service.version` and `container.id`, so a new release continues its alert

### [03.2]-[DELIVERY]

`observe` records each transition and queues a notification for every destination whose minimum severity the alert meets. Recovery goes to the destinations selected during firing. Both ways to send take a definition and include its slash-delimited descendants:
- `deliver_when_due` sends to one destination while you read its stream, a new notification within a second and a repeated one after its delay
- `deliver_to` sends once what is due by now, and stops when the receiver's timeout has passed

Requests that fail for now are repeated after a second, then after twice as long each time, up to 68 minutes. Receivers that send `Retry-After` get at least that long.

Keep a receiver's name and endpoint to resume outstanding deliveries. An endpoint change starts a separate queue. Webhooks and Slack use their URLs, PagerDuty uses its URL and routing key, and mail uses sender and recipient. Restoring a previous endpoint resumes its queue.

| [INDEX] | [RECEIVER] | [DELIVERY]                                                             |
| :-----: | :--------- | :--------------------------------------------------------------------- |
|  [01]   | Webhook    | JSON POST with a stable `Idempotency-Key`                              |
|  [02]   | PagerDuty  | Events API v2 trigger and resolve with the occurrence as `dedup_key`   |
|  [03]   | Slack      | Summary, times, evidence and occurrence ID through an incoming webhook |
|  [04]   | Mail       | Firing and recovery messages through SMTP with stable `Message-ID`     |

Slack messages split at 4,000 characters, with the occurrence ID on every part. Each part is a request of its own, with its own timeout and delay. Only acceptance of every part completes delivery. A receiver that may have seen any part of a firing still gets its recovery.

- `DeliveryReport::failures` names each failure. Permanent refusals have no retry time
- `History::deliveries` gives each delivery one `DeliveryStatus`, with its `state` and the requests sent in `attempts`
- `endpoint_id` of a delivery holds the endpoint fingerprint
- `accepted` returns alert identities with a firing receipt in retained history
- Pending notifications retain their occurrences until acceptance, refusal or suppression

### [03.3]-[UNCONFIRMED_PARTS]

Senders record each part before they send it. When one stops or loses the reply, `uncertain_part` of the delivery names the part that may have arrived. With `completed_parts: 2` and `uncertain_part: Some(3)`, Slack may already have posted part 3. Part numbers start at 1, and other receivers take one part.

At the next due attempt, the sender skips the confirmed parts and repeats the unconfirmed one. Notifications to webhooks, PagerDuty and mail carry a key by which the receiver can recognize the repeat. Slack takes none, so the sender emits a `tracing` warning first, or calls `Destination::on_resend` with a `Resend` in its place.

- Refusal of a repeat leaves the earlier outcome unknown. Confirmation clears it
- After the callback returns, the sender renews its claim. If another sender took over, it returns `StoreError::Displaced` and sends nothing
- When the outcome cannot be recorded, `DeliveryError::Record` holds the receipt or refusal. Read `history` for what the current sender knows
