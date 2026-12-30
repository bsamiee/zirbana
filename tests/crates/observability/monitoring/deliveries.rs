use core::future::ready;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, mem, pin::pin, slice, time::Duration};
use std::sync::nonpoison::Mutex;
use std::{io, sync::Arc};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::header::RETRY_AFTER;
use axum::http::{HeaderMap, HeaderValue};
use futures::stream;
use itertools::Itertools;
use jiff::SignedDuration;
use reqwest::StatusCode;
use rstest::rstest;
use sqlx::Connection;
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use tempfile::TempDir;
use tokio::task::JoinSet;
use zirbana_faults::{Failpoint, Fault, Pause, wire::served};
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::alerts::{Alert, AlertState, Delivery, DeliveryError, DeliveryFailure, DeliveryState, Occurrence, Receiver, Resend, Severity, Silence};

use crate::{Failure, Inbox, REQUEST_TIMEOUT, ReceiverState, SHOP, alert, at, availability, deliveries, evaluation, identity, occurrences, open_store, subject};

// --- [FIXTURES] ------------------------------------------------------------------------

const HOUR: i64 = 3_600;

#[derive(Debug, Clone, Copy)]
enum Lost {
    Reply,
    Sender,
    Receipt,
}

#[derive(Debug, Clone, Copy)]
enum Response {
    Nothing,
    Acknowledges,
    Silences,
    Recovers,
}

struct Slack {
    folder: TempDir,
    store: MonitoringStore,
    receivers: [Receiver; 1],
    _serving: JoinSet<io::Result<()>>,
}

impl Slack {
    async fn alerted(router: Router) -> Result<Self, Failure> {
        let ((folder, store), (endpoint, serving)) = (open_store()?, served(router).await?);
        let receivers = [Receiver::slack("oncall", endpoint.parse()?, REQUEST_TIMEOUT)?];
        let alert = Alert { rule: "availability".to_owned(), subject: subject("cart"), state: AlertState::Firing, severity: Severity::Warning, since: None, evidence: "x".repeat(5_000) };
        store.observe(SHOP, &evaluation("availability", [alert]), at(1), &receivers).await?;
        Ok(Self { folder, store, receivers, _serving: serving })
    }

    async fn failing(point: &Arc<Failpoint>, lost: StatusCode) -> Result<Self, Failure> {
        let point = Arc::clone(point);
        Self::alerted(Router::new().fallback(async move || point.call(ready(Ok("ok")), || lost).await)).await
    }

    fn reopened(&self) -> MonitoringStore { MonitoringStore::new(&self.folder.path().join("checks.sqlite")) }
}

fn silence(name: &str, created: i64, until: i64) -> Silence { Silence { definition: SHOP.to_owned(), rule: None, subject: subject(name), until: at(until), created: at(created), reason: None } }

const fn progress(delivery: &Delivery) -> (u32, bool) { (delivery.completed_parts, delivery.in_doubt) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REFUSALS]

#[tokio::test]
async fn a_refusal_is_named_with_its_reason_though_the_store_fails_after_it() -> Result<(), Failure> {
    let ((folder, store), receiver) = (open_store()?, Inbox::default());
    let ([oncall, _], _serving) = receiver.served().await?;
    let receivers = &[oncall];
    receiver.state().answer = StatusCode::BAD_REQUEST;
    receiver.state().reason = "evidence is too deep. ".repeat(1_000_000);
    store.observe(SHOP, &availability(AlertState::Firing), at(24), receivers).await?;
    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(folder.path().join("checks.sqlite"))).await?;
    sqlx::raw_sql(
        "CREATE TRIGGER failing BEFORE UPDATE OF record ON monitoring_occurrence WHEN NEW.record ->> '$.recipients[0].firing.state.kind' = 'refused' BEGIN SELECT RAISE(ABORT, 'disk full'); END",
    )
    .execute(&mut file)
    .await?;
    let unrecorded = store.deliver_to(SHOP, receivers, at(25)).await?;
    assert_matches!(&*unrecorded.failures, [failure] if matches!(&failure.source, DeliveryError::Record { outcome: Err(error), .. }
        if matches!(&**error, DeliveryError::Http { status: StatusCode::BAD_REQUEST, reason: Some(reason), .. } if reason.len() <= 4_096)), "the refusal survives a recording failure");
    assert_matches!(&*deliveries(&store).await?, [Delivery { state: DeliveryState::Sending { .. }, .. }]);
    sqlx::raw_sql("DROP TRIGGER failing").execute(&mut file).await?;
    let refused = store.deliver_to(SHOP, receivers, at(50)).await?;
    assert_matches!(&*refused.failures, [failure] if failure.source.is_refusal());
    assert_matches!(&*deliveries(&store).await?, [Delivery { state: DeliveryState::Refused { .. }, .. }]);
    Ok(())
}

#[rstest]
#[case::still_fires(Response::Nothing, true, &[true])]
#[case::ended_unheard(Response::Recovers, true, &[true, false])]
#[case::acknowledged(Response::Acknowledges, false, &[])]
#[case::silenced(Response::Silences, false, &[])]
#[tokio::test]
async fn a_refused_alert_counts_as_unaccepted_and_is_offered_again_until_somebody_takes_it(#[case] response: Response, #[case] counts: bool, #[case] told: &[bool]) -> Result<(), Failure> {
    let ((_folder, store), receiver) = (open_store()?, Inbox::default());
    let ([oncall, _], _serving) = receiver.served().await?;
    let receivers = &[oncall];
    let unaccepted = async |second| Ok::<_, Failure>(store.unaccepted(receivers, Duration::from_mins(5), at(second)).await?.len() == 1);
    receiver.state().answer = StatusCode::UNAUTHORIZED;
    store.observe(SHOP, &availability(AlertState::Firing), at(1), receivers).await?;
    assert_matches!(&*store.deliver_to(SHOP, receivers, at(2)).await?.failures, [failure] if failure.source.is_refusal() && failure.retry_at.is_some());
    let [occurrence] = <[Occurrence; 1]>::try_from(occurrences(&store, true).await?).map_err(|_| "expected one open alert")?;
    match response {
        Response::Nothing => {}
        Response::Acknowledges => assert!(store.acknowledge_alert(occurrence.id, at(3)).await?.is_some()),
        Response::Silences => store.silence(&silence("cart", 3, 2 * HOUR)).await?,
        Response::Recovers => store.observe(SHOP, &availability(AlertState::Clear), at(3), receivers).await?,
    }
    assert_eq!([unaccepted(300).await?, unaccepted(301 + 3).await?], [false, counts], "within the interval and after it");
    *receiver.state() = ReceiverState::default();
    store.deliver_to(SHOP, receivers, at(HOUR)).await?;
    assert_eq!(receiver.told().into_iter().map(|(_, firing)| firing).collect::<Vec<_>>(), told);
    assert!(!unaccepted(HOUR).await?, "nobody waits for an alert that was taken or that an operator took over");
    Ok(())
}

#[rstest]
#[case::at_once(None, 0, 1 + 300)]
#[case::once_its_silence_ends(Some(HOUR), 0, HOUR + 300)]
#[case::once_the_monitors_ahead_had_their_time(None, 2, 1 + 120 + 300)]
#[tokio::test]
async fn an_alert_counts_as_unaccepted_from_when_it_may_be_sent(#[case] silenced_until: Option<i64>, #[case] position: u32, #[case] counts: i64) -> Result<(), Failure> {
    let ((_folder, store), ([oncall, _], _serving)) = (open_store()?, Inbox::default().served().await?);
    let (store, receivers) = (store.with_peer_position(position, Duration::from_mins(1)), &[oncall]);
    store.observe(SHOP, &availability(AlertState::Firing), at(1), receivers).await?;
    if let Some(until) = silenced_until {
        store.silence(&silence("cart", 2, until)).await?;
    }
    let unaccepted = async |second| Ok::<_, Failure>(store.unaccepted(receivers, Duration::from_mins(5), at(second)).await?.len());
    assert_eq!([unaccepted(counts - 1).await?, unaccepted(counts).await?], [0, 1]);
    Ok(())
}

#[tokio::test]
async fn an_alert_below_every_receiver_counts_as_accepted() -> Result<(), Failure> {
    let ((_folder, store), receiver) = (open_store()?, Inbox::default());
    let ([oncall, _], _serving) = receiver.served().await?;
    let receivers = &[oncall.with_minimum(Severity::Critical)];
    store.observe(SHOP, &availability(AlertState::Firing), at(1), receivers).await?;
    assert_matches!(&*store.unaccepted(receivers, Duration::from_mins(5), at(1_000)).await?, []);
    Ok(())
}

#[rstest]
#[case::the_receiver_asks_for_a_minute(Some("60"), [0, 0, 1])]
#[case::the_receiver_fails(None, [1, 0, 0])]
#[tokio::test]
async fn a_receiver_is_left_alone_for_as_long_as_it_asks_whatever_becomes_of_the_alert(#[case] retry_after: Option<&'static str>, #[case] accepted: [u64; 3]) -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let point = Fault::LostReply.at(0);
    let headers = retry_after.into_iter().map(|seconds| (RETRY_AFTER, HeaderValue::from_static(seconds))).collect::<HeaderMap>();
    let answer = async move || point.call(ready(Ok(StatusCode::OK)), || (StatusCode::SERVICE_UNAVAILABLE, headers.clone())).await;
    let (endpoint, _serving) = served(Router::new().fallback(answer)).await?;
    let receivers = [Receiver::webhook("oncall", endpoint.parse()?, HeaderMap::new(), REQUEST_TIMEOUT)?];
    store.observe(SHOP, &evaluation("availability", ["cart", "mail"].map(|name| alert("availability", name, AlertState::Firing))), at(1), &receivers).await?;
    let first = store.deliver_to(SHOP, &receivers, at(2)).await?;
    let failed = first.failures.iter().map(|failure| failure.occurrence).exactly_one().map_err(|_| "expected one failure")?;
    store.acknowledge_alert(failed, at(3)).await?;
    let (early, late) = (store.deliver_to(SHOP, &receivers, at(40)).await?, store.deliver_to(SHOP, &receivers, at(70)).await?);
    assert_eq!([first, early, late].map(|report| report.accepted), accepted);
    Ok(())
}

// --- [SILENCES]

#[rstest]
#[case::everything("", None, "cart", 2, false)]
#[case::definition_above(SHOP, None, "cart", 2, false)]
#[case::name_that_begins_alike("sho", None, "cart", 2, true)]
#[case::rule(SHOP, Some("availability"), "cart", 2, false)]
#[case::other_rule(SHOP, Some("latency"), "cart", 2, true)]
#[case::other_subject(SHOP, None, "mail", 2, true)]
#[case::made_after_the_end(SHOP, None, "cart", 4, true)]
#[tokio::test]
async fn a_silence_mutes_what_it_names_and_what_ended_under_it(
    #[case] definition: &str,
    #[case] rule: Option<&str>,
    #[case] name: &str,
    #[case] created: i64,
    #[case] is_told: bool,
) -> Result<(), Failure> {
    let ((_folder, store), receiver) = (open_store()?, Inbox::default());
    let ([oncall, _], _serving) = receiver.served().await?;
    let receivers = &[oncall];
    store.observe("shop/web", &availability(AlertState::Firing), at(1), receivers).await?;
    store.silence(&Silence { definition: definition.to_owned(), rule: rule.map(str::to_owned), ..silence(name, created, 100) }).await?;
    store.observe("shop/web", &availability(AlertState::Clear), at(3), receivers).await?;
    store.deliver_to("shop/web", receivers, at(200)).await?;
    assert_eq!(receiver.told().len(), if is_told { 2 } else { 0 });
    Ok(())
}

// --- [SLACK]

#[tokio::test]
async fn a_silence_between_slack_parts_delays_only_the_unposted_tail() -> Result<(), Failure> {
    let posting = Pause::before(0);
    let requests = Arc::clone(&posting.point);
    let slack = Slack::failing(&requests, StatusCode::BAD_REQUEST).await?;
    let mut sending = pin!(slack.store.deliver_to(SHOP, &slack.receivers, at(2)));
    let posting = posting.during(sending.as_mut()).await?;
    slack.reopened().silence(&silence("cart", 2, 100)).await?;
    posting.resume();
    let (paused, waiting) = (sending.await?, slack.store.deliver_to(SHOP, &slack.receivers, at(99)).await?);
    assert_eq!((requests.calls(), [paused.accepted, waiting.accepted], paused.failures.len()), (1, [0, 0], 0));
    assert_matches!(&*deliveries(&slack.store).await?, [pending] if progress(pending) == (1, false));
    let resumed = slack.store.deliver_to(SHOP, &slack.receivers, at(100)).await?;
    assert_eq!((requests.calls(), resumed.accepted), (2, 1));
    Ok(())
}

#[tokio::test]
async fn acknowledging_an_alert_ends_its_retries_and_keeps_its_recovery() -> Result<(), Failure> {
    let requests = Fault::LostReply.at(1);
    let Slack { store, receivers, .. } = &Slack::failing(&requests, StatusCode::SERVICE_UNAVAILABLE).await?;
    let first = store.deliver_to(SHOP, receivers, at(2)).await?;
    let [failure] = <[DeliveryFailure; 1]>::try_from(first.failures).map_err(|_| "expected one failure")?;
    assert_eq!(progress(&failure.delivery), (1, true));
    let acknowledged = store.acknowledge_alert(failure.occurrence, at(50)).await?;
    assert_eq!(acknowledged.and_then(|occurrence| occurrence.acknowledged), Some(at(50)));
    let quiet = store.deliver_to(SHOP, receivers, at(100)).await?;
    assert_eq!((requests.calls(), quiet.accepted, quiet.failures.len()), (2, 0, 0));
    assert_matches!(&*deliveries(store).await?, [firing] if progress(firing) == (1, true) && matches!(firing.state, DeliveryState::Suppressed { .. }));
    store.observe(SHOP, &availability(AlertState::Clear), at(101), receivers).await?;
    let recovery = store.deliver_to(SHOP, receivers, at(102)).await?;
    assert_eq!((requests.calls(), recovery.accepted), (3, 1));
    Ok(())
}

#[tokio::test]
async fn a_late_slack_receipt_cannot_advance_another_senders_delivery() -> Result<(), Failure> {
    let posting = Pause::before(0);
    let requests = Arc::clone(&posting.point);
    let slack = Slack::failing(&requests, StatusCode::BAD_REQUEST).await?;
    let mut late = pin!(slack.store.deliver_to(SHOP, &slack.receivers, at(2)));
    let posting = posting.during(late.as_mut()).await?;
    let takeover = slack.reopened().deliver_to(SHOP, &slack.receivers, at(100)).await?;
    posting.resume();
    let displaced = late.await?;
    assert_matches!(&*displaced.failures, [DeliveryFailure { retry_at: None, source: DeliveryError::Displaced { outcome: Ok(_) }, .. }]);
    assert_eq!((takeover.accepted, takeover.resent.iter().map(|resend| resend.part).collect::<Vec<_>>(), requests.calls()), (1, vec![1], 3));
    assert_matches!(&*deliveries(&slack.store).await?, [done] if progress(done) == (2, false) && matches!(done.state, DeliveryState::Accepted { .. }));
    Ok(())
}

#[rstest]
#[case::its_tail_was_refused(Fault::LostRequest.at(1), StatusCode::BAD_REQUEST, None, (1, false), 3)]
#[case::its_first_part_may_have_arrived(Fault::LostReply.at(0), StatusCode::SERVICE_UNAVAILABLE, Some(64), (0, true), 2)]
#[tokio::test]
async fn whoever_may_have_heard_of_an_alert_hears_of_its_end(
    #[case] requests: Arc<Failpoint>,
    #[case] lost: StatusCode,
    #[case] silenced_until: Option<i64>,
    #[case] heard: (u32, bool),
    #[case] calls: usize,
) -> Result<(), Failure> {
    let Slack { store, receivers, .. } = &Slack::failing(&requests, lost).await?;
    let attempted = store.deliver_to(SHOP, receivers, at(2)).await?;
    assert_matches!(&*attempted.failures, [failure] if progress(&failure.delivery) == heard);
    if let Some(until) = silenced_until {
        store.silence(&silence("cart", 4, until)).await?;
    }
    store.observe(SHOP, &availability(AlertState::Clear), at(6), receivers).await?;
    let recovery = store.deliver_to(SHOP, receivers, at(7)).await?;
    assert_matches!(&*deliveries(store).await?, [firing, end]
        if progress(firing) == heard && matches!((&firing.state, &end.state), (DeliveryState::Suppressed { failure: Some(_), .. }, DeliveryState::Accepted { .. })));
    assert_eq!((recovery.accepted, requests.calls()), (1, calls), "only the recovery follows an alert that ended");
    Ok(())
}

#[tokio::test]
async fn a_refused_repeat_leaves_open_whether_the_first_arrived() -> Result<(), Failure> {
    let requests = Arc::new(AtomicUsize::new(0));
    let received = Arc::clone(&requests);
    let answer = async move || match received.fetch_add(1, Ordering::Relaxed) {
        0 => Err(StatusCode::SERVICE_UNAVAILABLE),
        1 => Err(StatusCode::BAD_REQUEST),
        _ => Ok("ok"),
    };
    let Slack { store, receivers, .. } = &Slack::alerted(Router::new().fallback(answer)).await?;
    for (second, is_refusal) in [(2, false), (100, true)] {
        let attempted = store.deliver_to(SHOP, receivers, at(second)).await?;
        assert_matches!(&*attempted.failures, [failure] if failure.source.is_refusal() == is_refusal && progress(&failure.delivery) == (0, true));
    }
    store.observe(SHOP, &availability(AlertState::Clear), at(101), receivers).await?;
    let recovery = store.deliver_to(SHOP, receivers, at(102)).await?;
    assert_matches!(&*deliveries(store).await?, [firing, end]
        if progress(firing) == (0, true) && matches!((&firing.state, &end.state), (DeliveryState::Suppressed { failure: Some(_), .. }, DeliveryState::Accepted { .. })));
    assert_eq!((recovery.accepted, requests.load(Ordering::Relaxed)), (1, 3), "who may have heard of the alert hears of its end");
    Ok(())
}

#[rstest]
#[case::lost_reply(Lost::Reply)]
#[case::interrupted(Lost::Sender)]
#[case::lost_receipt(Lost::Receipt)]
#[tokio::test]
async fn an_unconfirmed_slack_part_survives_restart_and_rate_limiting(#[case] lost: Lost) -> Result<(), Failure> {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let point = match lost {
        Lost::Reply => Fault::LostReply.at(1),
        Lost::Sender => Fault::Cancellation.at(1),
        Lost::Receipt => Failpoint::off(),
    };
    let (inbox, replies) = (Arc::clone(&requests), Arc::clone(&point));
    let router = Router::new().fallback(async move |body: Bytes| {
        inbox.lock().push(body);
        let response = replies.call(ready(Ok("ok")), || io::Error::from(io::ErrorKind::ConnectionReset)).await;
        let status = match replies.calls() {
            3 => StatusCode::TOO_MANY_REQUESTS,
            _ => StatusCode::OK,
        };
        (status, Body::from_stream(stream::once(ready(response))))
    });
    let slack = Slack::alerted(router).await?;
    if matches!(lost, Lost::Receipt) {
        let mut db = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(slack.folder.path().join("checks.sqlite"))).await?;
        let failing = "
            CREATE TRIGGER lost BEFORE UPDATE OF record ON monitoring_occurrence
            WHEN NEW.record ->> '$.recipients[0].firing.completedParts' = 2 AND NEW.record ->> '$.recipients[0].firing.attempts' = 2
            BEGIN SELECT RAISE(ABORT, 'disk full'); END
        ";
        sqlx::raw_sql(failing).execute(&mut db).await?;
    }
    let first = point.run(slack.store.deliver_to(SHOP, &slack.receivers, at(2))).await.transpose()?;
    let failures = first.as_ref().map(|report| report.failures.as_slice());
    match lost {
        Lost::Sender => assert_matches!(failures, None, "the sender stopped while waiting for the reply"),
        Lost::Receipt => assert_matches!(failures, Some([DeliveryFailure { source: DeliveryError::Record { outcome: Ok(_), .. }, .. }])),
        Lost::Reply => assert_matches!(failures, Some([DeliveryFailure { source: DeliveryError::Request(_), .. }])),
    }
    let (reopened, concurrent) = (slack.reopened(), slack.reopened());
    let [pending] = <[Delivery; 1]>::try_from(deliveries(&reopened).await?).map_err(|_| "expected one Slack delivery")?;
    assert_eq!(progress(&pending), (1, true), "the last request's reply is missing");
    let throttled = reopened.deliver_to(SHOP, &slack.receivers, at(100)).await?;
    assert_matches!(&*throttled.failures, [DeliveryFailure { source: DeliveryError::Http { status: StatusCode::TOO_MANY_REQUESTS, .. }, delivery, .. }] if progress(delivery) == (1, true));
    let (left, right) = tokio::join!(reopened.deliver_to(SHOP, &slack.receivers, at(200)), concurrent.deliver_to(SHOP, &slack.receivers, at(200)));
    let reports = [throttled, left?, right?];
    assert_eq!(reports.iter().map(|report| report.accepted).sum::<u64>(), 1, "only one sender owns the retry");
    assert_matches!(&*deliveries(&reopened).await?, [done] if progress(done) == (2, false) && matches!(done.state, DeliveryState::Accepted { .. }), "both parts confirmed");
    let occurrence = occurrences(&reopened, false).await?.into_iter().map(|occurrence| occurrence.id).exactly_one().map_err(|_| "expected one occurrence")?;
    let duplicate = Resend { receiver: "oncall".to_owned(), delivery: pending.id, occurrence, part: 2 };
    assert_eq!(reports.into_iter().flat_map(|report| report.resent).collect::<Vec<_>>(), [duplicate.clone(), duplicate], "each repeat of a part that may have arrived is reported");
    assert_matches!(requests.lock().as_slice(), [head, tail, limited, accepted] if head != tail && tail == limited && tail == accepted, "only the unconfirmed part repeats");
    Ok(())
}

// --- [WEBHOOKS]

#[tokio::test]
async fn a_repeated_notification_carries_the_key_of_the_first() -> Result<(), Failure> {
    let ((_folder, store), receiver) = (open_store()?, Inbox::default());
    let ([oncall, _], _serving) = receiver.served().await?;
    let receivers = &[oncall];
    for (state, second) in [(AlertState::Firing, 24), (AlertState::Clear, 25)] {
        store.observe(SHOP, &availability(state), at(second), receivers).await?;
    }
    let owed = deliveries(&store).await?.into_iter().map(|delivery| delivery.id.to_string()).collect::<Vec<_>>();
    receiver.state().answer = StatusCode::SERVICE_UNAVAILABLE;
    store.deliver_to(SHOP, receivers, at(26)).await?;
    let ([replacement, _], _replacement) = Inbox::default().served().await?;
    assert_eq!(store.deliver_to(SHOP, slice::from_ref(&replacement), at(40)).await?.accepted, 0);
    receiver.state().answer = StatusCode::OK;
    let (one, other) = tokio::join!(store.deliver_to(SHOP, receivers, at(40)), store.deliver_to(SHOP, receivers, at(40)));
    assert_eq!([one?, other?].map(|report| report.failures.len()), [0, 0]);
    let ReceiverState { keys, notifications, .. } = mem::take(&mut *receiver.state());
    assert_eq!(keys, notifications.iter().map(|notification| notification.delivery.to_string()).collect::<Vec<_>>(), "the header names the notification");
    assert_eq!((keys.first(), keys.iter().unique().collect::<Vec<_>>()), (owed.first(), owed.iter().collect()), "the one whose answer was lost comes first and again");
    assert_eq!(notifications.last().map(|notification| notification.firing), Some(false), "the end is told last");
    assert_eq!(store.accepted(&[identity(SHOP, "availability", "cart"), identity(SHOP, "availability", "mail")]).await?, [identity(SHOP, "availability", "cart")].into());
    Ok(())
}

#[tokio::test]
async fn a_failing_receiver_is_asked_every_five_minutes_at_the_longest() -> Result<(), Failure> {
    let ((_folder, store), receiver) = (open_store()?, Inbox::default());
    let ([oncall, _], _serving) = receiver.served().await?;
    let receivers = &[oncall];
    receiver.state().answer = StatusCode::BAD_GATEWAY;
    store.observe(SHOP, &availability(AlertState::Firing), at(0), receivers).await?;
    let mut now = at(1);
    let mut waits = Vec::new();
    for _ in 0..12 {
        let report = store.deliver_to(SHOP, receivers, now).await?;
        let next = report.failures.iter().find_map(|failure| failure.retry_at).ok_or("no retry was planned")?;
        waits.push(next.duration_since(now).as_secs());
        now = next + SignedDuration::from_secs(1);
    }
    assert_eq!(waits, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300, 300]);
    Ok(())
}
