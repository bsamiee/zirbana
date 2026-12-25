use core::error::Error;
use core::time::Duration;
use std::io;
use std::sync::mpsc::{Receiver, channel};

use axum::Router;
use axum::body::Bytes;
use axum::http::StatusCode;
use tokio::process::Command;
use tokio::task::JoinSet;
use tokio::time::sleep;
use zirbana_faults::wire::served;
use zirbana_monitoring::storage::Notification;

use super::{Answer, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

const PROBED: [&str; 10] = ["--namespace", "tools", "--environment", "production", "--name", "cart", "--location", "office", "--every", "1s"];

async fn receiving() -> io::Result<(String, Receiver<Notification>, JoinSet<io::Result<()>>)> {
    let (sender, received) = channel();
    let kept = async move |body: Bytes| serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&body)).ok().and_then(|sent| sender.send(sent).ok()).ok_or(StatusCode::BAD_REQUEST);
    let (endpoint, serving) = served(Router::new().fallback(kept)).await?;
    Ok((format!("{endpoint}/alerts"), received, serving))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn objectives_of_one_probe_keep_their_alerts_and_receivers_apart() -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[])?;
    let ((pager, on_call, _paging), (desk, tickets, _filing)) = (receiving().await?, receiving().await?);
    let asked = async |arguments: &[&str]| {
        let mut command = project.engine(arguments);
        command.args(PROBED);
        Command::from(command).output().await.map(Answer::from)
    };
    let probed = asked(&["telemetry", "probe", "tcp://127.0.0.1:1"]).await?;
    assert_eq!(probed.status, Some(69), "{}", probed.stderr);
    sleep(Duration::from_secs(1)).await;

    let judged = async |objective: &str, receiver: &str, rules: &[&str]| {
        let stated = ["telemetry", "slo", objective, "--target", "0.9", "--window", "1m", "--webhook", receiver];
        let answer = asked(&[&stated[..], rules].concat()).await?;
        assert_eq!(answer.status, Some(0), "{objective}: {}", answer.stderr);
        Ok::<_, io::Error>(())
    };
    let told = |received: &Receiver<Notification>| received.try_iter().map(|sent| (sent.alert.rule, sent.firing)).collect::<Vec<_>>();
    let alert = |rule: &str, is_firing: bool| (rule.to_owned(), is_firing);
    for _ in 0..2 {
        judged("pages", &pager, &["--alert=fast=0.1:1m:1m"]).await?;
        judged("tickets", &desk, &["--alert=fast=0.1:1m:1m", "--alert=slow=0.1:1m:1m"]).await?;
    }
    assert_eq!((told(&on_call), told(&tickets)), (vec![alert("fast", true)], vec![alert("fast", true), alert("slow", true)]));

    judged("tickets", &desk, &["--alert=fast=0.1:1m:1m"]).await?;
    assert_eq!((told(&on_call), told(&tickets)), (Vec::new(), vec![alert("slow", false)]), "a rule that is left out ends for its own objective alone");
    judged("tickets", &desk, &[]).await?;
    assert_eq!((told(&on_call), told(&tickets)), (Vec::new(), vec![alert("fast", false)]), "an objective without rules ends its alerts and no other");
    Ok(())
}
