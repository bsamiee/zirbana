use core::{assert_matches, time::Duration};
use std::collections::BTreeMap;
use std::sync::nonpoison::Mutex;
use std::{io, sync::Arc};

use axum::{Json, Router};
use reqwest::StatusCode;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::{net::TcpListener, task::JoinSet};
use zirbana_faults::wire::served;
use zirbana_monitoring::alerts::{Alert, AlertState, DeliveryError, DeliveryState, Receiver, Severity};

use crate::{Failure, REQUEST_TIMEOUT, SHOP, alert, at, deliveries, evaluation, open_store};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn relay(answer: &'static str) -> Result<(String, Arc<Mutex<Vec<String>>>, JoinSet<io::Result<()>>), Failure> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let (url, received) = (format!("smtp://{}", listener.local_addr()?), Arc::<Mutex<Vec<String>>>::default());
    let inbox = Arc::clone(&received);
    let serving = JoinSet::from_iter([async move {
        loop {
            let mut session = BufReader::new(listener.accept().await?.0);
            session.write_all(b"220 relay\r\n").await?;
            let (mut line, mut is_content) = (String::new(), false);
            while session.read_line(&mut line).await? > 0 {
                let text = line.trim_end().to_owned();
                line.clear();
                let reply = match (is_content, text.split(' ').next()) {
                    (true, _) if text != "." => {
                        inbox.lock().push(text);
                        continue;
                    }
                    (true, _) => answer,
                    (false, Some("DATA")) => "354 go on",
                    (false, Some("EHLO")) => "250 relay",
                    (false, _) => "250 ok",
                };
                is_content = reply.starts_with("354");
                session.write_all(format!("{reply}\r\n").as_bytes()).await?;
            }
        }
    }]);
    Ok((url, received, serving))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::small(10, true)]
#[case::beyond_the_limit(600_000, false)]
#[tokio::test]
async fn pagerduty_opens_and_resolves_one_incident_with_as_much_evidence_as_it_takes(#[case] length: usize, #[case] is_whole: bool) -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let events = Arc::<Mutex<Vec<Value>>>::default();
    let received = Arc::clone(&events);
    let answer = async move |Json(event): Json<Value>| {
        let reply = json!({ "status": "success", "dedup_key": event.get("dedup_key") });
        received.lock().push(event);
        (StatusCode::ACCEPTED, Json(reply))
    };
    let (endpoint, _serving) = served(Router::new().fallback(answer)).await?;
    let receivers = [Receiver::pagerduty("oncall", Some(endpoint.parse()?), "key".to_owned().into(), REQUEST_TIMEOUT)?];
    let firing = Alert {
        rule: "disk".to_owned(),
        subject: BTreeMap::from([("host.name".to_owned(), "web".to_owned())]),
        state: AlertState::Firing,
        severity: Severity::Critical,
        since: None,
        evidence: "x".repeat(length),
    };
    store.observe(SHOP, &evaluation("disk", [firing]), at(1), &receivers).await?;
    store.observe(SHOP, &evaluation::<()>("disk", []), at(2), &receivers).await?;
    assert_eq!(store.deliver_to(SHOP, &receivers, at(3)).await?.accepted, 2);
    let events = events.lock();
    let [trigger, resolve] = &events[..] else { return Err("expected two events".into()) };
    let stated = ["/event_action", "/payload/source", "/payload/severity"].map(|at| trigger.pointer(at).and_then(Value::as_str));
    assert_eq!(stated, [Some("trigger"), Some("web"), Some("critical")]);
    assert_eq!((trigger.pointer("/payload/custom_details").is_some(), trigger.to_string().len() <= 512_000), (is_whole, true));
    assert_eq!((resolve.get("event_action"), resolve.get("dedup_key"), resolve.get("payload")), (Some(&json!("resolve")), trigger.get("dedup_key"), None));
    Ok(())
}

#[rstest]
#[case::another_incident(StatusCode::ACCEPTED, "other")]
#[case::another_status(StatusCode::OK, "")]
#[tokio::test]
async fn pagerduty_took_no_event_unless_it_names_its_incident(#[case] status: StatusCode, #[case] key: &'static str) -> Result<(), Failure> {
    let (_folder, store) = open_store()?;
    let answer = async move |Json(event): Json<Value>| (status, Json(json!({ "status": "success", "dedup_key": if key.is_empty() { event.get("dedup_key").cloned() } else { Some(json!(key)) } })));
    let (endpoint, _serving) = served(Router::new().fallback(answer)).await?;
    let receivers = [Receiver::pagerduty("oncall", Some(endpoint.parse()?), "key".to_owned().into(), REQUEST_TIMEOUT)?];
    store.observe(SHOP, &evaluation("disk", [alert("disk", "web", AlertState::Firing)]), at(1), &receivers).await?;
    let report = store.deliver_to(SHOP, &receivers, at(2)).await?;
    assert_matches!(&*report.failures, [failure] if failure.delivery.in_doubt && matches!(failure.source, DeliveryError::Http { status: answered, .. } if answered == status));
    Ok(())
}

#[rstest]
#[case::taken("250 queued", 1, |state: &DeliveryState| matches!(state, DeliveryState::Accepted { .. }))]
#[case::refused_for_good("550 no such mailbox", 0, |state: &DeliveryState| matches!(state, DeliveryState::Refused { .. }))]
#[case::refused_for_now("451 try later", 0, |state: &DeliveryState| matches!(state, DeliveryState::Pending { .. }))]
#[tokio::test]
async fn mail_goes_out_once_the_relay_takes_it(#[case] answer: &'static str, #[case] accepted: u64, #[case] is_expected: fn(&DeliveryState) -> bool) -> Result<(), Failure> {
    let ((_folder, store), (url, received, _serving)) = (open_store()?, relay(answer).await?);
    let receivers = [Receiver::mail("oncall", &url.into(), "Shop <alerts@example.com>", "ann@example.com", Duration::from_secs(5))?];
    store.observe(SHOP, &evaluation("disk", [alert("disk", "web\r\nBcc: eve@example.com", AlertState::Firing)]), at(1), &receivers).await?;
    let report = store.deliver_to(SHOP, &receivers, at(2)).await?;
    let sent = deliveries(&store).await?;
    assert_eq!(report.accepted, accepted, "{:?}", report.failures);
    let [delivery] = &*sent else { return Err("expected one delivery".into()) };
    assert!(is_expected(&delivery.state), "{delivery:?}");
    let received = received.lock();
    let header = received.iter().take_while(|line| !line.is_empty()).collect::<Vec<_>>();
    assert!(header.iter().any(|line| line.contains(&delivery.id.to_string())), "the key by which a repeat is recognized: {header:?}");
    assert!(!header.iter().any(|line| line.starts_with("Bcc")), "{header:?}");
    Ok(())
}
