use core::{assert_matches, pin::pin, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::Itertools;
use jiff::SignedDuration;
use rstest::rstest;
use serde::Serialize;
use serde_json::Value;
use sqlx::Connection;
use sqlx_sqlite::{SqliteConnectOptions, SqliteConnection};
use zirbana_faults::{Failpoint, Fault, Pause};
use zirbana_monitoring::alerts::{Alert, AlertIdentity, AlertState, Delivery, DeliveryError, DeliveryFailure, DeliveryState, Occurrence, Receiver, Severity, Silence};

use crate::{Answer, ENDED, Event, FIRING, Failure, REFUSED, REQUEST_TIMEOUT, Request, SHOP, Site, TAKEN, Transport, UNCONFIRMED, WEB, alert, at, evaluation, silence, subject};

// --- [VALUES] --------------------------------------------------------------------------

const HOUR: i64 = 3_600;

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn requests<Evidence: Serialize>(transport: Transport, firing: Alert<Evidence>) -> Result<Vec<Request>, Failure> {
    let site = Site::open(transport).await?;
    let monitor = site.monitor("only");
    for (alerts, second) in [(vec![firing], 1), (Vec::new(), 2)] {
        monitor.store.observe(&evaluation(WEB, second, "disk", alerts), slice::from_ref(&site.receiver)).await?;
    }
    assert_eq!(monitor.deliver(3).await?.accepted, 2, "an alert and its end");
    Ok(site.inbox.requests())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ALERTS]

#[rstest]
#[case::while_it_fires(&[(2, REFUSED)], &[true, true])]
#[case::ended_unheard(&[(2, REFUSED), (20, ENDED)], &[true, true, false])]
#[case::acknowledged_unheard(&[(2, REFUSED), (20, Event::Acknowledgement), (21, ENDED)], &[true])]
#[case::silenced_unheard(&[(2, REFUSED), (20, Event::Silence(silence(20, 2 * HOUR))), (21, ENDED)], &[true])]
#[case::perhaps_heard(&[(2, UNCONFIRMED), (20, ENDED)], &[true, true, false])]
#[case::perhaps_heard_and_acknowledged(&[(2, UNCONFIRMED), (20, Event::Acknowledgement)], &[true])]
#[case::perhaps_heard_acknowledged_and_ended(&[(2, UNCONFIRMED), (20, Event::Acknowledgement), (21, ENDED)], &[true, false])]
#[case::perhaps_heard_and_ended_in_a_silence(&[(2, UNCONFIRMED), (20, Event::Silence(silence(20, 2 * HOUR))), (21, ENDED)], &[true, false])]
#[case::perhaps_heard_and_then_refused(&[(2, UNCONFIRMED), (10, REFUSED), (20, ENDED)], &[true, true, false])]
#[case::silenced_everywhere(&[(2, Event::Silence(Silence { definition: String::new(), ..silence(2, 2 * HOUR) })), (3, ENDED)], &[])]
#[case::silenced_by_name(&[(2, Event::Silence(Silence { rule: Some("availability".to_owned()), subject: subject("cart"), ..silence(2, 2 * HOUR) })), (3, ENDED)], &[])]
#[case::beside_a_definition_that_begins_alike(&[(2, Event::Silence(Silence { definition: "sho".to_owned(), ..silence(2, 2 * HOUR) })), (3, ENDED)], &[true, false])]
#[case::beside_another_silenced_rule(&[(2, Event::Silence(Silence { rule: Some("latency".to_owned()), ..silence(2, 2 * HOUR) })), (3, ENDED)], &[true, false])]
#[case::beside_another_silenced_subject(&[(2, Event::Silence(Silence { subject: subject("mail"), ..silence(2, 2 * HOUR) })), (3, ENDED)], &[true, false])]
#[case::silenced_after_its_end(&[(3, ENDED), (4, Event::Silence(silence(4, 2 * HOUR)))], &[true, false])]
#[tokio::test]
async fn an_alert_is_offered_until_it_is_taken_or_muted_and_whoever_may_have_heard_of_it_hears_of_its_end(#[case] events: &[(i64, Event)], #[case] told: &[bool]) -> Result<(), Failure> {
    let site = Site::open(Transport::Webhook).await?;
    let monitor = site.monitor("only");
    monitor.play(&[(1, FIRING)]).await?;
    monitor.play(events).await?;
    monitor.play(&[(HOUR, TAKEN)]).await?;
    assert_eq!(site.inbox.notifications().iter().map(|sent| sent.firing).collect::<Vec<_>>(), told);
    Ok(())
}

#[rstest]
#[case::at_once(&[], |receiver: Receiver| receiver, Some(1 + 300))]
#[case::while_it_is_refused(&[(2, REFUSED)], |receiver: Receiver| receiver, Some(1 + 300))]
#[case::once_its_silence_ends(&[(2, Event::Silence(silence(2, HOUR)))], |receiver: Receiver| receiver, Some(HOUR + 300))]
#[case::once_the_monitors_ahead_had_their_time(&[], |receiver: Receiver| receiver.with_delay(Duration::from_mins(2)), Some(1 + 120 + 300))]
#[case::never_below_every_receiver(&[], |receiver: Receiver| receiver.with_minimum(Severity::Critical), None)]
#[case::never_once_somebody_took_it(&[(2, TAKEN)], |receiver: Receiver| receiver, None)]
#[case::never_once_an_operator_took_over(&[(2, REFUSED), (3, Event::Acknowledgement)], |receiver: Receiver| receiver, None)]
#[tokio::test]
async fn an_alert_counts_as_unaccepted_from_when_it_may_be_sent(#[case] events: &[(i64, Event)], #[case] adjusted: fn(Receiver) -> Receiver, #[case] counted: Option<i64>) -> Result<(), Failure> {
    let site = Site::open(Transport::Webhook).await?;
    let site = Site { receiver: adjusted(site.receiver), ..site };
    let monitor = site.monitor("only");
    monitor.play(&[(1, FIRING)]).await?;
    monitor.play(events).await?;
    let unaccepted = async |second| Ok::<_, Failure>(monitor.store.unaccepted(slice::from_ref(&site.receiver), Duration::from_mins(5), at(second)).await?.len());
    let from = counted.unwrap_or(10 * HOUR);
    assert_eq!([unaccepted(from - 1).await?, unaccepted(from).await?], [0, usize::from(counted.is_some())]);
    Ok(())
}

#[tokio::test]
async fn a_new_endpoint_hears_of_open_alerts_and_the_former_one_still_hears_of_their_end() -> Result<(), Failure> {
    let site = Site::open(Transport::Webhook).await?;
    let store = site.monitor("only").store;
    let receivers = [site.receiver.clone(), Transport::Webhook.receiver("oncall", &format!("{}/next", site.endpoint), REQUEST_TIMEOUT)?];
    let (firing, clear) = (AlertState::Firing, AlertState::Clear);
    for (definition, state, second, told) in [("mail", firing, 1, 0..2), (WEB, firing, 1, 0..1), (WEB, firing, 2, 0..2), (WEB, clear, 3, 1..2)] {
        store.observe(&evaluation(definition, second, "availability", [alert("availability", "cart", state)]), &receivers[told]).await?;
    }
    for receiver in &receivers {
        store.deliver_to(SHOP, receiver, at(4)).await?;
        let told = site.inbox.notifications().into_iter().map(|sent| (sent.alert.definition, sent.firing));
        assert_eq!(told.collect::<Vec<_>>(), [true, false].map(|firing| (WEB.to_owned(), firing)), "{receiver:?}");
    }
    let [web, mail] = [WEB, "mail"].map(|definition| evaluation(definition, 4, "availability", [alert("availability", "cart", firing)]));
    let told = AlertIdentity { definition: WEB.to_owned(), rule: "availability".to_owned(), subject: subject("cart") };
    assert_eq!((store.accepted(&web).await?, store.accepted(&mail).await?), (BTreeSet::from([told]), BTreeSet::new()));
    Ok(())
}

// --- [FAILURES]

#[tokio::test]
async fn a_receiver_is_left_alone_for_as_long_as_it_asks_though_the_alert_it_put_off_is_acknowledged() -> Result<(), Failure> {
    let site = Site::open(Transport::Webhook).await?;
    let monitor = site.monitor("only");
    let alerts = ["cart", "mail"].map(|name| alert("availability", name, AlertState::Firing));
    monitor.store.observe(&evaluation(WEB, 1, "availability", alerts), slice::from_ref(&site.receiver)).await?;
    site.inbox.state().answer = Answer::Later;
    let failures = monitor.deliver(2).await?.failures;
    assert_matches!(&*failures, [failure] if failure.retry_at() >= Some(at(52)), "{failures:?}");
    monitor.store.acknowledge_alert(failures[0].occurrence, at(3)).await?;
    site.inbox.state().answer = Answer::Taken;
    assert_eq!([monitor.deliver(40).await?, monitor.deliver(70).await?].map(|report| report.accepted), [0, 1]);
    Ok(())
}

#[tokio::test]
async fn a_failing_receiver_is_asked_every_five_minutes_at_the_longest() -> Result<(), Failure> {
    let site = Site::open(Transport::Webhook).await?;
    let monitor = site.monitor("only");
    monitor.play(&[(0, FIRING)]).await?;
    site.inbox.state().answer = Answer::Status("502 away");
    let (mut now, mut waits) = (at(1), Vec::new());
    for _ in 0..12 {
        let report = monitor.store.deliver_to(SHOP, &site.receiver, now).await?;
        let next = report.failures.iter().find_map(DeliveryFailure::retry_at).ok_or("no retry was planned")?;
        waits.push(next.duration_since(now).as_secs());
        now = next + SignedDuration::from_secs(1);
    }
    assert_eq!(waits, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300, 300]);
    Ok(())
}

// --- [INTERRUPTIONS]

#[rstest]
#[case::the_sender_ends(Fault::Cancellation.at(0), Answer::Taken, None)]
#[case::the_receipt_is_not_recorded(Failpoint::off(), Answer::Taken, Some(true))]
#[case::the_refusal_is_not_recorded(Failpoint::off(), Answer::Status("400 too deep"), Some(false))]
#[tokio::test]
async fn a_message_that_may_have_arrived_is_sent_again_by_one_sender_and_named(#[case] point: Arc<Failpoint>, #[case] answer: Answer, #[case] is_taken: Option<bool>) -> Result<(), Failure> {
    let site = Site::open(Transport::Slack).await?;
    let monitor = site.monitor("only");
    monitor.play(&[(1, FIRING)]).await?;
    let mut file = SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(site.folder.path().join("only"))).await?;
    let failing = "
        CREATE TRIGGER failing BEFORE UPDATE OF record ON monitoring_occurrence
        WHEN EXISTS (SELECT 1 FROM json_each(NEW.record, '$.recipients') WHERE value ->> '$.firing.state' <> 'sending')
        BEGIN SELECT RAISE(ABORT, 'disk full'); END
    ";
    sqlx::raw_sql(failing).execute(&mut file).await?;
    site.inbox.state().answer = answer;
    site.inbox.state().point = Some(Arc::clone(&point));
    let first = point.run(monitor.deliver(2)).await.transpose()?;
    let unrecorded = first.iter().flat_map(|report| &report.failures).map(|failure| match &failure.source {
        DeliveryError::Unrecorded { outcome: Ok(_), .. } => Ok(true),
        DeliveryError::Unrecorded { outcome: Err(refusal), .. } if matches!(&**refusal, DeliveryError::Http { reason, .. } if reason == "too deep") => Ok(false),
        other => Err(other.to_string()),
    });
    assert_eq!(unrecorded.collect::<Vec<_>>(), is_taken.map(Ok::<_, String>).into_iter().collect::<Vec<_>>(), "what became of it is named though the store failed after it");

    sqlx::raw_sql("DROP TRIGGER failing").execute(&mut file).await?;
    site.inbox.state().answer = Answer::Taken;
    let (one, other) = (site.monitor("only"), site.monitor("only"));
    let (left, right) = tokio::join!(one.deliver(100), other.deliver(100));
    let reports = [left?, right?];
    assert_eq!(reports.iter().map(|report| (report.accepted, report.resent.len())).sorted().collect::<Vec<_>>(), [(0, 0), (1, 1)], "one sender alone owns the retry");
    assert_matches!(&*site.inbox.requests(), [first, repeat] if first.content == repeat.content);
    Ok(())
}

#[rstest]
#[case::that_was_taken_as_well(Answer::Taken)]
#[case::that_nobody_confirmed(Answer::Status("503 overloaded"))]
#[tokio::test]
async fn a_late_receipt_counts_beside_the_repeat_of_another_sender(#[case] repeated: Answer) -> Result<(), Failure> {
    let (site, posting) = (Site::open(Transport::Slack).await?, Pause::before(0));
    let (monitor, next) = (site.monitor("only"), site.monitor("only"));
    monitor.play(&[(1, FIRING)]).await?;
    site.inbox.state().point = Some(Arc::clone(&posting.point));
    let mut late = pin!(monitor.deliver(2));
    let posting = posting.during(late.as_mut()).await?;
    site.inbox.state().answer = repeated;
    let takeover = next.deliver(100).await?;
    posting.resume();
    let receipt = late.await?;
    assert_eq!((takeover.resent.len(), receipt.accepted, receipt.failures.len()), (1, 1, 0), "{:?}", receipt.failures);
    let occurrences = next.occurrences(false).await?;
    assert_matches!(&*occurrences.iter().flat_map(Occurrence::deliveries).collect::<Vec<_>>(), [Delivery { state: DeliveryState::Accepted, in_doubt: false, .. }]);
    next.deliver(HOUR).await?;
    assert_eq!(site.inbox.requests().len(), 2, "nobody sends it a third time");
    Ok(())
}

// --- [TRANSPORTS]

#[rstest]
#[case::webhook_that_refuses_without_an_end(Transport::Webhook, Answer::Status("400 too deep"), DeliveryState::Refused, false)]
#[case::webhook_that_never_answers(Transport::Webhook, Answer::Never, DeliveryState::Pending, true)]
#[case::slack_behind_a_page(Transport::Slack, Answer::Status("200 <html>"), DeliveryState::Pending, true)]
#[case::pagerduty_behind_a_page(Transport::PagerDuty, Answer::Status("202 <html>"), DeliveryState::Pending, true)]
#[case::mail_refused_for_good(Transport::Mail, Answer::Status("550 no such mailbox"), DeliveryState::Refused, false)]
#[case::mail_refused_for_now(Transport::Mail, Answer::Later, DeliveryState::Pending, false)]
#[case::mail_that_nobody_confirms(Transport::Mail, Answer::Never, DeliveryState::Pending, true)]
#[tokio::test]
async fn a_receiver_in_trouble_gets_the_same_notification_again(#[case] transport: Transport, #[case] answer: Answer, #[case] state: DeliveryState, #[case] in_doubt: bool) -> Result<(), Failure> {
    let site = Site::open(transport).await?;
    let (monitor, impatient) = (site.monitor("only"), transport.receiver("oncall", &site.endpoint, Duration::from_secs(1))?);
    monitor.play(&[(1, FIRING)]).await?;
    site.inbox.state().answer = answer;
    let failures = monitor.store.deliver_to(SHOP, &impatient, at(2)).await?.failures;
    assert_matches!(&*failures, [failure] if (failure.delivery.state, failure.delivery.in_doubt) == (state, in_doubt), "{failures:?}");
    site.inbox.state().answer = Answer::Taken;
    let again = monitor.deliver(HOUR).await?;
    let is_recognized = transport != Transport::Slack;
    assert_eq!((again.accepted, again.resent.len()), (1, usize::from(in_doubt && !is_recognized)), "{:?}", again.failures);
    let requests = site.inbox.requests();
    assert_eq!((requests.len(), requests.iter().map(|request| (&request.key, request.content.as_object())).all_equal()), (2, true), "{requests:?}");
    assert_eq!(requests.iter().map(|request| request.key.is_some()).collect::<Vec<_>>(), [is_recognized; 2], "whether a receiver can tell a repeat");
    Ok(())
}

#[rstest]
#[case::slack_in_sections(Transport::Slack, 5_000, true)]
#[case::slack_beyond_fifty_sections(Transport::Slack, 200_000, false)]
#[case::pagerduty_whole(Transport::PagerDuty, 5_000, true)]
#[case::pagerduty_beyond_its_limit(Transport::PagerDuty, 600_000, false)]
#[tokio::test]
async fn a_message_has_as_much_evidence_as_its_receiver_takes_and_says_how_much_is_left(#[case] transport: Transport, #[case] length: usize, #[case] is_whole: bool) -> Result<(), Failure> {
    let evidence = "x".repeat(length);
    let firing = Alert { rule: "disk".to_owned(), subject: subject("web"), state: AlertState::Firing, severity: Severity::Warning, since: None, evidence: &evidence };
    let messages = requests(transport, firing).await?;
    let message = messages.first().ok_or("expected a message")?;
    let whole = message.content.to_string();
    let sections = message.content["blocks"].as_array().into_iter().flatten().filter_map(|section| section.pointer("/text/text")?.as_str());
    let (parts, [most, longest]) = if transport == Transport::Slack { (sections.collect::<Vec<_>>(), [50, 3_000]) } else { (vec![whole.as_str()], [1, 512_000]) };
    assert!(parts.len() <= most && parts.iter().all(|part| part.chars().count() <= longest), "{} parts", parts.len());
    let shown = parts.concat();
    assert_eq!((shown.contains(&evidence), shown.contains("more characters of this alert.")), (is_whole, !is_whole));
    Ok(())
}

#[tokio::test]
async fn pagerduty_opens_and_resolves_one_incident() -> Result<(), Failure> {
    let subject = BTreeMap::from([("host.name".to_owned(), "web".to_owned())]);
    let events = requests(Transport::PagerDuty, Alert { subject, severity: Severity::Critical, ..alert("disk", "", AlertState::Firing) }).await?;
    let [trigger, resolve] = &*events else { return Err("expected two events".into()) };
    let stated = ["/event_action", "/payload/source", "/payload/severity"].map(|field| trigger.content.pointer(field).and_then(Value::as_str));
    assert_eq!(stated, [Some("trigger"), Some("web"), Some("critical")]);
    assert_eq!((resolve.content["event_action"].as_str(), &resolve.key, resolve.content.get("payload")), (Some("resolve"), &trigger.key, None));
    Ok(())
}

#[tokio::test]
async fn slack_gets_names_as_text_and_no_more_than_one_message_a_second() -> Result<(), Failure> {
    let messages = requests(Transport::Slack, alert("disk", "<web>", AlertState::Firing)).await?;
    assert!(messages.iter().all(|message| message.content["text"].as_str().is_some_and(|text| text.contains("&lt;web&gt;"))), "{messages:?}");
    assert_matches!(&*messages, [firing, ended] if ended.arrived.duration_since(firing.arrived) >= Duration::from_secs(1));
    Ok(())
}

#[tokio::test]
async fn a_name_adds_no_header_to_a_mail() -> Result<(), Failure> {
    let mails = requests(Transport::Mail, alert("disk", "web\r\nBcc: eve@example.com", AlertState::Firing)).await?;
    let header = mails.iter().find_map(|mail| Some(mail.content.as_str()?.split_once("\r\n\r\n")?.0)).ok_or("expected a mail")?;
    assert!(!header.lines().any(|line| line.starts_with("Bcc")), "{header}");
    Ok(())
}
