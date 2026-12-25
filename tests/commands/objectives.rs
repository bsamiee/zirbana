use std::error::Error;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::Duration;

use serde_json::Value;

use super::{Answer, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

const PROBED: [&str; 10] = ["--namespace", "tools", "--environment", "production", "--name", "cart", "--location", "office", "--every", "1s"];

fn receiving() -> Result<(SocketAddr, Receiver<Value>), Box<dyn Error>> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let (address, (sender, received)) = (listener.local_addr()?, channel());
    thread::spawn(move || {
        listener.incoming().flatten().try_for_each(|mut asked| {
            let mut reader = BufReader::new(asked.try_clone()?);
            let head = reader.by_ref().lines().map_while(Result::ok).take_while(|line| !line.is_empty()).collect::<Vec<_>>();
            let length = head.iter().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length: ")?.parse().ok()).unwrap_or_default();
            let mut body = vec![0; length];
            reader.read_exact(&mut body)?;
            sender.send(serde_json::from_slice(&body)?)?;
            write!(asked, "HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n")?;
            Ok::<_, Box<dyn Error>>(())
        })
        .ok()
    });
    Ok((address, received))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn objectives_of_one_probe_keep_their_alerts_and_receivers_apart() -> Result<(), Box<dyn Error>> {
    let project = Project::new(&[])?;
    let (pager, paged) = receiving()?;
    let (desk, filed) = receiving()?;
    let failed = Answer::of(project.engine(&["telemetry", "probe", "tcp://127.0.0.1:1"]).args(PROBED))?;
    assert_eq!(failed.status, Some(69), "{}", failed.stderr);
    thread::sleep(Duration::from_secs(1));

    let judged = |objective: &str, rules: &[&str], receiver: SocketAddr| {
        let mut command = project.engine(&["telemetry", "slo", objective, "--target", "0.9", "--window", "1m", "--webhook", &format!("http://{receiver}/alerts")]);
        command.args(PROBED).args(rules.iter().flat_map(|rule| ["--alert", rule]));
        Answer::of(&mut command).map(|answer| assert_eq!(answer.status, Some(0), "{}", answer.stderr))
    };
    for _ in 0..2 {
        judged("pages", &["fast=0.1:1m:1m"], pager)?;
        judged("tickets", &["fast=0.1:1m:1m", "slow=0.1:1m:1m"], desk)?;
    }
    let told = |received: &Receiver<Value>| received.try_iter().map(|sent| (sent.pointer("/alert/rule").and_then(Value::as_str).map(str::to_owned), sent.get("firing").and_then(Value::as_bool))).collect::<Vec<_>>();
    let alert = |rule: &str, is_firing| (Some(rule.to_owned()), Some(is_firing));
    assert_eq!((told(&paged), told(&filed)), (vec![alert("fast", true)], vec![alert("fast", true), alert("slow", true)]));

    judged("tickets", &["fast=0.1:1m:1m"], desk)?;
    assert_eq!((told(&paged), told(&filed)), (Vec::new(), vec![alert("slow", false)]), "a rule that is left out ends for its own objective alone");
    Ok(())
}
