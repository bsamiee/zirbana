# [MONITORING]

`zirbana-monitoring` checks whether addresses answer, compares the results with a service level objective, judges stored metrics by limits, and tells receivers when an alert starts and ends. Monitors on different machines can share their alerts, and machines can decide together which of them is silent.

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
use std::error::Error;
use std::path::Path;
use std::pin::pin;
use std::time::Duration;

use futures::StreamExt;
use jiff::Timestamp;
use reqwest::Url;
use zirbana_monitoring::alerts::{Receiver, Severity};
use zirbana_monitoring::probes::{ProbeIdentity, Target};
use zirbana_monitoring::{MonitoringStore, Probe, ServiceLevelObjective};

pub async fn watch_shop(endpoint: Url, receiver: Url) -> Result<(), Box<dyn Error>> {
    let (minute, limit) = (Duration::from_secs(60), Duration::from_secs(10));
    let identity = ProbeIdentity { namespace: "shop", environment: "production", name: "storefront", location: "frankfurt" };
    let probe = Probe::new(identity, Target::try_from(endpoint)?, &[], minute)?.timeout(limit);
    let objective = ServiceLevelObjective::new("pages".to_owned(), "0.999".parse()?, 30 * 24 * 60 * minute, minute, ["page=0.02:5m:1h".parse()?])?;
    let store = MonitoringStore::new(Path::new("observations.sqlite3"));
    let receivers = [Receiver::webhook("oncall", receiver, Default::default(), limit)?.with_minimum(Severity::Warning)];

    let checking = async {
        let mut checks = pin!(probe.checks());
        while let Some(check) = checks.next().await {
            store.record_checks(identity, [&check]).await?;
            let report = store.evaluate(identity, &objective, Timestamp::now()).await?;
            store.observe(&report.evaluation(), &receivers).await?;
        }
        Ok::<_, Box<dyn Error>>(())
    };
    let delivering = store.deliver_when_due("shop", &receivers[0]).for_each(async |report| match report {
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

`alerts`, `thresholds`, `schedules`, `comparison` and `contact` calculate from what you give them and need no feature. Settings and reports implement `JsonSchema` of `schemars`.

## [01]-[PROBES]

Each check is one attempt over a new connection, without a retry. It passes when the address answers in time:

| [INDEX] | [TARGET]              | [PASSES_WITH]                                                                    |
| :-----: | :-------------------- | :------------------------------------------------------------------------------- |
|  [01]   | `http://`, `https://` | Status from 200 to 226 and the first MiB of the body. `HttpRequest` changes both |
|  [02]   | `tcp://host:port`     | Connection                                                                       |
|  [03]   | `tls://host`          | Handshake with a trusted certificate, on port 443 unless you name another        |
|  [04]   | `grpc://`, `grpcs://` | `SERVING` from `grpc.health.v1.Health/Check`, for the service in the path        |

- Names with IPv6 and IPv4 addresses are tried in turn over `tcp://` and `tls://`, 250 ms apart or once one fails, and the first to connect wins
- Without a path, gRPC asks about the whole server, and one that lacks the health service passes too, as it answered
- `Target::with_any_answer` lets each status from 200 to 451 pass without reading the body, for a page that only has to be there
- Redirects are not followed and fail. Event streams pass on their status alone
- Requests go through the proxy in `HTTP_PROXY` or `HTTPS_PROXY`, so the check fails when the proxy does. Loopback addresses skip it
- No alert warns of a certificate that expires soon. `Check` has its `Validity`, and `Validity::left` the share of its lifetime that remains
- Stored checks keep what an objective needs: how many requests there were, how many failed and the `FailureKind`. Log the `Check` for the rest

## [02]-[OBJECTIVES]

`ObjectiveReport::state` is `Firing` once failures have spent the whole error budget, `Clear` once the missing checks can no longer spend it, and `Undetermined` until then. New probes therefore have no result for most of their first window, unless they fail too often before that. Give the objective the interval of the probe, since a shorter one has intervals without a check.

Objectives over the requests of your visitors work the same way, with more than one request per interval. Take the `Traffic` of each interval from a histogram, as for [comparisons](#04-comparisons), and record it once:

```rust
use std::error::Error;
use std::time::Duration;

use jiff::Timestamp;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::comparison::Traffic;
use zirbana_monitoring::probes::{CheckResult, ProbeIdentity};

pub async fn record_minute(store: &MonitoringStore, started: Timestamp, traffic: &Traffic) -> Result<(), Box<dyn Error>> {
    let requests = ProbeIdentity { namespace: "shop", environment: "production", name: "checkout", location: "proxy" };
    if let Some(minute) = CheckResult::requests(started, traffic, Some(Duration::from_millis(500))) {
        store.record_checks(requests, [minute]).await?;
    }
    Ok(())
}
```

- Requests that took longer than the stated time count as failed. All in a bucket that spans this time do, so state the bound of a bucket
- Error budgets are a share of all requests in the window, and `Availability` counts requests
- Intervals without requests count neither way. Record nothing for an interval nobody read
- Unread intervals count at worst as failed, with the requests of an average interval, or with one request while none was seen
- `outages` begin with an interval that fails more often than the target allows, and end with one that does not

Pass all results you have for a probe to `record_checks` in one call, as when a store begins with days of history. When results share a start, the one that counted more requests stays, then the one with more failures. `latest_check` gives the newest start, where a program that counts requests goes on after a restart. `MonitoringStore` deletes checks after 90 days, and `retain` changes that. `retention` reads the ages in force. `evaluate` refuses a longer window, and one that ends ahead. The file can be the one of a `TelemetryStore`, by its [rules for sharing](../telemetry/README.md#05-store).

## [03]-[ALERTS]

Each rule judges a subject and gives an `AlertState`. The states are ordered `Clear`, `Undetermined`, `Firing`, so `min` combines conditions that must all hold and `max` those of which one is enough.

Call `observe` with an `Evaluation`: a definition, the time it was judged at, its rules, their alerts and how much of the subjects it covered. Each firing alert starts one `Occurrence`, which keeps its ID until it recovers.

| [INDEX] | [COVERAGE]  | [ALERTS]                                                                                                 |
| :-----: | :---------- | :------------------------------------------------------------------------------------------------------- |
|  [01]   | `Except`    | Those below a listed source turn undetermined unless they fire. Others the evaluation leaves out recover |
|  [02]   | `Only`      | Those with the stated labels recover when the evaluation leaves them out, and others stay                |
|  [03]   | `Continued` | Those the evaluation leaves out stay, as more evaluations at this time follow                            |

- Without a stated coverage, an evaluation read every source: `Except` with an empty list
- List a source that nobody could read by the labels its subjects share, such as `host.name=web`. One without labels stands for all
- State in `Alert::since` when the condition began, if the evidence shows it. [Peers](#034-peers) then give the occurrence the same ID
- Each occurrence opens once the former one of its alert has ended, or later
- Use one definition name per group of rules. Open alerts of a rule that the evaluation no longer names recover
- Send the pages of a large scan as `Continued` with one definition and time, then the last one as `Except`. The first alert per subject wins
- Evaluations at a later time supersede a scan. One at the same time counts after `Only` and `Continued`, and not after `Except`
- End the alerts of a removed machine with an empty evaluation that covers `Only` its labels. Its series are forgotten too
- `retain_definitions` ends all alerts of definitions below a parent that are no longer in use
- `history` reads occurrences with their deliveries, and the active silences
- Recovered alerts leave after 90 days once their deliveries have ended. `retain` changes that
- `retain` also sets the age of signals, when a `TelemetryStore` shares the file, and leaves their limits in bytes
- `silence` delays firing notifications for what a `Silence` names, a definition with everything below it
- `acknowledge_alert` ends firing notifications for one occurrence

### [03.1]-[THRESHOLDS]

`evaluate_metrics` compares metrics of a `TelemetryStore` with their limits and returns one alert per series, ready for `observe`. This function alerts on a queue.

```toml
[dependencies]
zirbana-telemetry = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["storage"] }
```

```rust
#![feature(default_field_values)]

use std::collections::BTreeSet;
use std::error::Error;
use std::path::Path;

use jiff::Timestamp;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::thresholds::MetricRule;
use zirbana_telemetry::{ServiceIdentity, TelemetryStore};

pub async fn judge_queue(file: &Path) -> Result<(), Box<dyn Error>> {
    let now = Timestamp::now();
    let (telemetry, store) = (TelemetryStore::new(file), MonitoringStore::new(file));
    let depth = MetricRule { rule: "queue-depth=above:1000:10m:3m".parse()?, metric: "queue.depth".to_owned(), origin: ServiceIdentity::default(), .. };
    let (evaluation, failures) = store.evaluate_metrics("queue", &[depth], &telemetry, BTreeSet::new(), now).await?;
    store.observe(&evaluation, &[]).await?;
    failures.into_iter().next().map_or(Ok(()), |failure| Err(failure.into()))
}
```

When a metric cannot be read, its failure stands beside the evaluation. The others are judged, and open alerts turn undetermined unless they fire. Pass the sources that gave no samples in place of the empty set, by the labels their series share, such as `host.name=web`. Their open alerts turn undetermined as well, and `absent` rules say nothing about them. `MetricRule::origin` selects the services whose series are judged. `MetricRule::reading` judges a counter by its `Rate` per second in place of its value, or by its `Increase` within the time the rule holds. `restarts=above:2:10m:3m` then fires after more than 2 restarts in 10 minutes. `except` leaves out series with a label.

Rules have a text form, which `Display` writes and `FromStr` reads. It has no severity and reads as a warning.

| [INDEX] | [TEXT]                                  | [FIRES_WHEN]                                                           |
| :-----: | :-------------------------------------- | :--------------------------------------------------------------------- |
|  [01]   | `name=above:<limit>:<held>:<fresh-for>` | Samples exceeded the limit for `held`, the last one within `fresh-for` |
|  [02]   | `name=below:<limit>:<held>:<fresh-for>` | Samples were under the limit for `held`, in the same way               |
|  [03]   | `name=absent:<held>`                    | Series had no sample for `held`                                        |
|  [04]   | `name=<budget>:<short>:<long>`          | Both windows of an objective spend that share of its error budget      |

- Set `fresh-for` longer than the sample interval. Longer gaps restart the hold, and missing samples leave a firing limit undetermined
- `absent` knows the series that `observe` has stored. Retire a series by its labels with `Coverage::Only`
- Attributes identify a series, except `deployment.id`, `service.version` and `container.id`, so a new release continues its alert

### [03.2]-[DELIVERY]

`observe` queues a notification for every receiver whose minimum severity the alert meets. `recipients` of the occurrence has one entry for each, with the delivery of the `firing` and, once the alert ended, of its `recovery`. Only a receiver that heard of the alert, or still will, gets the second one. Both ways to send take a definition and include its slash-delimited descendants:
- `deliver_when_due` sends to one receiver what becomes due while you read its stream, within a second. It reports when it has sent something
- `deliver_to` sends to one receiver what is due by now, and stops when it has sent for as long as the receiver's timeout

`Delivery::state` says what became of a notification, `at` since or until when, and `outcome` what the last attempt brought, a receipt or a failure:

| [INDEX] | [STATE]     | [MEANING]                                                                         |
| :-----: | :---------- | :-------------------------------------------------------------------------------- |
|  [01]   | `Pending`   | Due at `at`. After a failure the wait doubles from a second up to five minutes    |
|  [02]   | `Sending`   | One sender has it until `at`. After that another may repeat it                    |
|  [03]   | `Throttled` | Receiver asked with `Retry-After` for nothing before `at`, whichever alert is due |
|  [04]   | `Refused`   | Receiver refused it, as with a revoked key. It is offered again after 15 minutes  |
|  [05]   | `Accepted`  | Receiver confirmed it                                                             |

`withheld` says why nobody sends the notification of a firing alert, whatever its state. `is_owed` holds for what is neither withheld nor accepted:

| [INDEX] | [REASON]       | [WITHHELD]                                                                         |
| :-----: | :------------- | :--------------------------------------------------------------------------------- |
|  [01]   | `Acknowledged` | For good                                                                           |
|  [02]   | `Silenced`     | For good, as the alert ended in a silence                                          |
|  [03]   | `Repeats`      | While the named occurrence of the same alert, which the receiver knows of, goes on |
|  [04]   | `Refused`      | For good, as the alert ended after its refusal, and somebody else knows of it      |

- Peers share what a receiver asked for with `Retry-After`, also when the alert it refused is acknowledged
- Refused notifications are offered again while the alert fires, and also after it ended if no receiver took it
- `Receiver::with_delay` holds each notification back for that long. Use it on [monitors behind another](#034-peers)
- `accepted` returns which alerts of an evaluation have a firing receipt in retained history
- `DeliveryReport::failures` names each failure with its cause, and `retry_at` the time of the next attempt

When every receiver fails, no alert can say so. `unaccepted` lists the alerts that nobody took within a stated time, except those acknowledged. The time begins once a silence and the `with_delay` of the receiver have ended and the [monitors ahead](#034-peers) had their turn. Send a heartbeat to an outside service only while that list is empty.

Keep a receiver's name and endpoint to resume outstanding deliveries. An endpoint change starts a separate queue. Webhooks and Slack use their URLs, PagerDuty uses its URL and routing key, and mail uses sender and recipient. Name and endpoint together give the ID under which `recipients` holds an entry. Restoring a previous endpoint resumes its queue.

| [INDEX] | [RECEIVER] | [DELIVERY]                                                             |
| :-----: | :--------- | :--------------------------------------------------------------------- |
|  [01]   | Webhook    | JSON POST with a stable `Idempotency-Key`                              |
|  [02]   | PagerDuty  | Events API v2 trigger and resolve with the occurrence as `dedup_key`   |
|  [03]   | Slack      | Summary, times, occurrence ID and evidence through an incoming webhook |
|  [04]   | Mail       | Firing and recovery messages through SMTP with stable `Message-ID`     |

Every notification is one request. Slack takes 50 sections of 3,000 characters in a message, and PagerDuty 512,000 bytes. Both get the beginning of longer evidence, with a line that says how much more the monitor has. The store keeps all of it. Slack takes about one message per second, so a sender waits that long after each.

### [03.3]-[UNCONFIRMED_DELIVERIES]

Senders record each attempt before they make it. `in_doubt` of a delivery says that an earlier attempt may have arrived, as its reply was lost or its sender stopped. In the state `Sending`, the present one may have arrived too.

At the next due attempt, the sender repeats the notification. Webhooks, PagerDuty and mail get a key by which the receiver can recognize the repeat. Slack takes none, so `DeliveryReport::resent` names each notification that was sent to it again. A receiver that may have seen the firing still gets its recovery.

- Refusal of a repeat leaves the earlier outcome unknown. Confirmation clears it
- Receipts count whenever they arrive, also after another sender has repeated the notification. Nobody sends it again then
- When the store fails after an answer, `DeliveryError::Unrecorded` holds the receipt or refusal beside the failure of the store
- Read `history` for what the current sender knows
- `DeliveryError::kind` says in the words of `std::io::ErrorKind` whether to repeat, and `is_refusal` whether the receiver refused for good
- Redirects are refusals, as HTTP 4xx are except 408, 409, 425 and 429

### [03.4]-[PEERS]

Run the same evaluations on a second machine, and alerts continue when the first is lost. Each monitor keeps its own `MonitoringStore` and tells its peers what it knows through log records in a `TelemetryStore`. Let the telemetry store of each machine [deliver](../telemetry/README.md#06-export) to the other, here under the name `other`. Call `exchange` every few seconds.

```rust
use std::time::Duration;

use jiff::Timestamp;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::alerts::Peers;
use zirbana_monitoring::storage::StoreError;
use zirbana_telemetry::{ServiceIdentity, TelemetryStore};

pub async fn exchange(store: &MonitoringStore, telemetry: &TelemetryStore) -> Result<(), StoreError> {
    let origin = ServiceIdentity::new("shop", "production", "monitor");
    let telemetry = &telemetry.with_destinations(["other"]);
    let peers = Peers { telemetry, origin, definitions: &["shop"], probes: &[], receivers: &[], wait: Duration::ZERO };
    store.exchange(&peers, Timestamp::now()).await
}
```

Let one monitor tell the receivers first. Set the time below longer than a record takes from one `exchange` to that of the other, such as a minute, and give the next monitor twice as much:

| [INDEX] | [WHO_EVALUATES]               | [SET]                                        | [EFFECT]                                          |
| :-----: | :---------------------------- | :------------------------------------------- | :------------------------------------------------ |
|  [01]   | All monitors, all the time    | `Receiver::with_delay` on each but the first | Others tell what no record shows as told          |
|  [02]   | One, and another in its place | `Peers::wait` on all of them                 | Own alerts are told at once, those heard of later |

If the first monitor is lost, its alerts arrive that much later. A notification keeps the `wait` of the `exchange` that brought it, and it counts from whatever let the notification go: the end of a silence, the time of its next attempt or that of a `Retry-After`. The recovery of an alert you only heard of counts as your own once you find it.

- Monitors with one namespace, environment and service name in `origin` are peers. Add the host to it if you like
- `exchange` takes alerts whose definition lies below one of `definitions`. Keep machine names out of definitions that peers share
- Records in any order give the same state. Recovery is final, and the earliest end and acknowledgement count
- Occurrences of one alert that overlap are told once. The receiver hears of the oldest, unless it accepted a younger one before
- When all monitors evaluate, state in `since` when the readings began to fail, the same on each monitor
- Monitors that state another beginning hold an occurrence each, and an acknowledgement reaches one of them
- When the first monitor cannot reach a receiver, the next one tells it after its time
- States replace each other in the history, and one that returns, such as a former severity, is written again
- All that is open is written again once a day, or twice within the retention of logs if that is shorter
- Alerts too large for the telemetry store stay with their monitor, and a `tracing` warning names them

Machines that probe and have no receivers call `forward` with their evaluations in place of `observe`. Their `exchange` writes the newest one of each definition, and every monitor that reads it applies it. State in `Peers::receivers` whom to tell of them on the monitor whose turn it is, and leave the list empty on the others. That monitor tells at once, and the others after their `wait`. Forward whole evaluations, as a newer one replaces the former.

New machines learn the open alerts with their deliveries, the silences and the series that `absent` rules know, and continue where the lost monitor stopped. The position in the history is part of the `MonitoringStore`, so a restart continues as well.

Name your probes in `probes` if one location is to continue the objectives of another. It then takes every check it lacks, from probes with the same namespace, environment and name, also for a time in which it was off itself. Where it has a check of its own in an interval, that one decides. It passes on its own checks alone, and gets them back from its peers when it lost its file. Checks of the day are written once an hour, and those of former days once a day.

## [04]-[COMPARISONS]

`Limits::compare` says whether a new release runs worse than its predecessor while both serve requests. Ask it as often as you like while a rollout waits. It takes counts and needs no feature.

```rust
#![feature(default_field_values)]

use std::error::Error;

use zirbana_monitoring::comparison::{Limits, Outcomes, Sample, Share, Traffic, Verdict};

pub fn may_continue(stable: &[(u64, u64)], candidate: &[(u64, u64)]) -> Result<bool, Box<dyn Error>> {
    let limits = Limits { errors: Some(Share::try_from(0.01)?), .. };
    let sample = |periods: &[(u64, u64)]| {
        let periods = periods.iter().map(|&(requests, failed)| Traffic { outcomes: Outcomes { succeeded: requests - failed, failed, .. }, ..Traffic::default() });
        Sample { requests: Some(periods.collect()), restarts: None }
    };
    match limits.compare([(Some(&sample(stable)), &sample(candidate))]) {
        Verdict::Within(_) => Ok(true),
        Verdict::Exceeded(measures) => Err(measures.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ").into()),
        Verdict::Inconclusive(_) => Ok(false),
    }
}
```

- `errors` limits the share of failed requests above that of the predecessor, `latency` the relative rise of a percentile
- `restarts` limits the restarts of the release alone, also without any traffic
- Without a predecessor, `errors` counts from zero and `latency` is left out, as after one that answered no request
- Pass every program of a release in one call. The release is as good as the worst of them, and `confidence` holds for all together
- `Sample::requests` is `None` for a program that serves none, such as a worker. Its restarts alone count
- Limits on requests do not apply to it, so a release of workers alone is `Within` them at once
- Nothing to judge is `Inconclusive`, as while no copy of the release runs
- Empty lists of periods mean that nobody read them. Periods of zero requests were read
- Requests that are `unknown` in `outcomes` may have failed. `errors` then stays open, and `latency` is judged
- With the feature `storage`, `Sample::since` takes a sample from the release statistics of a `TelemetryStore`
- `Sample::since` begins with the first period that starts at or after the stated time
- Requests a proxy answers itself, as when it reaches no copy, count for the release behind it
- Network failures that hit the machines of one release alone look like a worse release
- `latencies` is the `Histogram` of successful requests. Collect it from the upper bound and count of each bucket, the last under `Duration::MAX`
- Requests count as evenly spread inside a bucket no wider than the limit allows, or than a millisecond, which no visitor notices
- Buckets that grow by 19%, as four per doubling do, serve limits from a fifth up
- In a wider bucket, the first and the last one included, the percentile can lie anywhere between the bounds
- `Gap::Coarse` says that no number of requests decides in such a bucket
- Releases may count with other bounds. Only those count at which each period of both knows how many requests were slower

Give a sample one `Traffic` per collection period, and let the sample of the predecessor begin some thirty periods before the release. In a long step, pass the newest periods of the release alone, as many as `needed` says and sixty at least. Calm hours before would otherwise hide an outage for as long as a day. Failures come in bursts, and the predecessor shows how large they usually are: the more its periods differ, the more requests decide. How the release itself varies does not count, so an outage cannot hide behind its own size. One bad period alone decides nothing. Bursts longer than a period count as more than one, so take periods of a minute rather than of a second.

Each measure has an `Interval` for its true value. `Exceeded` means that the interval of the release lies beyond that of the predecessor and the limit, `Within` that it lies below both. A release that equals its predecessor is called worse with a probability below one minus `confidence`, over all looks, signals and programs together, as long as its bursts are no larger than those before. A sample of few periods, or bursts too rare to be in it, weaken that. These intervals come from ten equal periods:

| [INDEX] | [FAILURES_OF_100] | [INTERVAL_AT_1_000_REQUESTS] | [AT_20_000]    | [AT_1_000_000] |
| :-----: | :---------------: | :--------------------------- | :------------- | :------------- |
|  [01]   |         0         | 0% to 0.77%                  | 0% to 0.05%    | 0% to 0.001%   |
|  [02]   |         1         | 0.20% to 2.72%               | 0.72% to 1.33% | 0.95% to 1.05% |
|  [03]   |         5         | 2.70% to 8.09%               | 4.35% to 5.68% | 4.89% to 5.10% |

`Limits::needed` gives the collection periods after which a release that equals its predecessor is `Within`, for a share of the traffic. When 1% of 500 requests per period fail and one point more is allowed, it takes 10 periods at the whole traffic and 134 at a twentieth. `None` means that no number of requests decides, as with a limit of zero, buckets that are too wide, no limit on requests or no program that serves any.

Limits on latency decide sooner. With 1,000 requests per period and a limit of a fifth, an equal release is `Within` after 5 to 8 periods, and one that takes twice as long is `Exceeded` after 2.

## [05]-[CONTACT]

`Locations::contacts` says which machines or routes a group of observers still reaches. Each observer probes them as you like and writes a record to a store all of them share. It takes no feature.

```rust
use std::collections::BTreeMap;
use std::time::Duration;

use zirbana_monitoring::contact::{Attempt, Contact, Locations, Observations, StoreTime};

type Record = (StoreTime, Observations<String>);
type Round = BTreeMap<String, Option<Attempt>>;

pub fn record(previous: Option<Record>, round: Option<Round>) -> Observations<String> { Observations::following(previous, round) }

pub fn contacts(records: &BTreeMap<String, Record>, observers: &[String], now: StoreTime) -> BTreeMap<String, Contact<String, String>> {
    let enrolled = observers.iter().map(|observer| (observer.clone(), Some(observer.clone()))).collect();
    Locations { enrolled, gateways: BTreeMap::new(), fresh_for: Duration::from_secs(60) }.contacts(records, now)
}
```

- `StoreTime` is the time the store gave a record, as `LastModified` of an object. Clocks of observers never decide
- `following` takes the former record with its time and keeps since when a subject is silent, so each observer needs one record alone
- Pass `None` as the round until a new process has looked for the first time
- State every subject the observer looks at in a round, with `None` where a probe has no result yet. The others are forgotten
- `Silent` counts observers that reach something else at the moment, of all enrolled ones, silent ones included
- `gateways` names the host a subject is reached through. Behind one that does not answer, a subject is `Unknown`
- `losses` tells a loss from an outage of the network. It asks for most of the observers, never fewer than 2, and for a time you state
