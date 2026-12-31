use core::assert_matches;
use core::error::Error;
use std::io;
use std::path::Path;

use jiff::Timestamp;
use serde_json::{Value, json};
use sysexits::ExitCode;
use zirbana::decoding::read;
use zirbana::names::Name;
use zirbana_deployment::controller::{ControllerReport, RefusedEngine, Request, Status};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_filesystem::digest;

use crate::support::checkout::with;
use crate::support::deployment::Deployment;
use crate::support::machines::Machine;
use crate::support::succeeded;

// --- [VALUES] --------------------------------------------------------------------------

const ASSETS: &str = "ZIRBANA_ENGINE_ASSETS";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn revision<const MACHINES: usize>(shop: &Deployment<MACHINES>, on: &Machine) -> Result<(Timestamp, String), Box<dyn Error>> {
    const LINK: &str = r#"stat --format=%.6Y "$0" && readlink "$0""#;
    let link = EngineHome::System.path(Location::Controllers).join(&shop.project.name).join("current");
    let shown = on.exec(&["sh", "-c", LINK, &link.display().to_string()])?;
    let [moved, target] = shown.split_ascii_whitespace().collect::<Vec<_>>().try_into().map_err(|words| format!("no installed engine on {}: {words:?}", on.name()))?;
    let (seconds, micros) = moved.split_once('.').ok_or("no time of the link")?;
    Ok((Timestamp::from_microsecond(format!("{seconds}{micros}").parse()?)?, target.to_owned()))
}

fn refusal<'status>(status: &'status Status, on: &Machine) -> Option<&'status RefusedEngine> {
    match &status.machines.get(on.name())?.report {
        ControllerReport::Reported { refused, .. } => refused.as_ref(),
        _ => None,
    }
}

fn has_reported(status: &Status, machine: &str, since: Timestamp) -> bool {
    matches!(status.machines.get(machine).map(|status| &status.report), Some(ControllerReport::Reported { last_seen, .. }) if *last_seen > since)
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn engine_running(folder: &Path, command: &str) -> io::Result<()> {
    let program = format!("#!/bin/sh\n{command}\n");
    let assets = ["zirbana-linux-x64", "zirbana-linux-arm64"];
    fs_err::create_dir(folder)?;
    assets.into_iter().try_for_each(|asset| fs_err::write(folder.join(asset), &program))?;
    let sha256 = hex::encode(digest(program.as_bytes())?);
    fs_err::write(folder.join("SHA256SUMS"), assets.map(|asset| format!("{sha256}  {asset}\n")).concat())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_engine_that_fails_replaces_nothing_a_good_one_goes_to_the_leader_last_and_an_installation_takes_the_others_along() -> Result<(), Box<dyn Error>> {
    const REASON: &str = "this engine reads no state";
    let shop = Deployment::on("engines", ["edge", "web"]).await?.with_shared_state().await?;
    let [leader, standby] = &shop.machines;
    shop.define(&json!([]), &json!({}))?;
    shop.install_controller(leader).await?;
    shop.install_controller(standby).await?;
    let revisions = || shop.machines.each_ref().map(|machine| revision(&shop, machine)).into_iter().collect::<Result<Vec<_>, _>>();
    let (installed, elected) = (revisions()?, shop.leadership().await?);

    let failing = shop.path("failing");
    engine_running(&failing, &format!("echo '{REASON}' >&2\nexit 1"))?;
    succeeded(shop.engine(&["controller", "update", "production"]).env(ASSETS, &failing).output().await?)?;
    let status = shop.controllers_until(|status| refusal(status, standby).is_some()).await?;
    assert_matches!((refusal(&status, standby), refusal(&status, leader)), (Some(refused), None) if refused.reason.contains(REASON), "{status:?}");
    assert_eq!((revisions()?, shop.leadership().await?), (installed.clone(), elected), "the engine that was refused replaced nothing");

    let install = ["controller", "install", "production", "machine:web", "--credentials", "/root/controller.env"];
    let requested = |status: &Status, on: &Machine| status.machines.get(on.name())?.requested.clone();
    let refused = shop.engine(&install).env(ASSETS, &failing).output().await?;
    assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::Unavailable), "an installation whose service does not start: {refused:?}");
    let returned = Timestamp::now();
    shop.controllers_until(|status| has_reported(status, standby.name(), returned)).await?;
    let targets = |revisions: &[(Timestamp, String)]| revisions.iter().map(|(_, target)| target.clone()).collect::<Vec<_>>();
    assert_eq!(targets(&revisions()?), targets(&installed), "the former engine works again");

    shop.define_in(&json!({ "timeout": "9m" }), &json!([]), &json!({}))?;
    let next = shop.path("next");
    let present = leader.exec(&["sh", "-c", "echo $0", &EngineHome::System.path(Location::Engine { version: "*" }).display().to_string()])?;
    engine_running(&next, &format!("exec {} \"$@\"", present.trim()))?;
    let updating = Timestamp::now();
    succeeded(shop.engine(&["controller", "update", "production"]).env(ASSETS, &next).output().await?)?;
    let is_updated = |status: &Status, since: Timestamp| {
        let has_moved = |machine: &Machine| revision(&shop, machine).is_ok_and(|(moved, _)| moved > since);
        shop.machines.iter().all(|machine| has_moved(machine) && requested(status, machine) == Some(Request::Fulfilled))
    };
    shop.controllers_until(|status| is_updated(status, updating) && status.leader.is_some()).await?;
    let updated = revisions()?;
    assert_matches!(updated.as_slice(), [(led, first), (stood_by, second)] if stood_by < led && ![first, second].into_iter().any(|target| targets(&installed).contains(target)), "{updated:?}");

    shop.define_in(&json!({ "timeout": "8m" }), &json!([]), &json!({}))?;
    let installing = Timestamp::now();
    let answer: Status = read(succeeded(shop.engine(&install).arg("--json").env(ASSETS, &next).output().await?)?.as_bytes())?;
    assert_matches!((requested(&answer, standby), requested(&answer, leader)), (Some(Request::Fulfilled), Some(Request::Open { .. })), "{answer:?}");
    shop.controllers_until(|status| is_updated(status, installing)).await?;
    Ok(())
}

#[tokio::test]
async fn a_silent_controller_is_named_comes_back_on_a_new_server_and_leaves_with_its_machine() -> Result<(), Box<dyn Error>> {
    const CREDENTIALS: [&str; 2] = ["cat", "/root/controller.env"];
    let shop = Deployment::on("replaced", ["edge", "spare", "web"]).await?.with_shared_state().await?;
    let [former, next, leader] = &shop.machines;
    let edge = |machine: &Machine| with(machine.declaration(), &json!({ "id": "machine:edge", "upkeep": { "firewall": true } }));
    let define = |others: Option<Value>| {
        let machines = others.into_iter().chain([leader.declaration()]).collect::<Vec<_>>();
        shop.define(&json!([]), &json!({ "machines": machines, "operators": [shop.network.subnet().to_string()] }))
    };
    let rules = |machine: &Machine| machine.exec(&["nft", "list", "table", "inet", "host-firewall"]);
    define(Some(edge(former)))?;
    shop.converge().await?;
    shop.install_controller(leader).await?;
    shop.install_controller(former).await?;

    former.exec(&["systemctl", "stop", &shop.controller_unit()])?;
    let status = shop.controllers_until(|status| !status.silent.is_empty()).await?;
    assert_eq!(status.silent.keys().map(Name::as_ref).collect::<Vec<_>>(), ["edge"], "{status:?}");

    define(Some(edge(next)))?;
    shop.converge().await?;
    let replaced = Timestamp::now();
    let status = shop.controllers_until(|status| has_reported(status, "edge", replaced)).await?;
    assert!(status.silent.is_empty(), "{status:?}");
    assert_eq!(next.exec(&CREDENTIALS)?, leader.exec(&CREDENTIALS)?, "the new server has the credentials of the leader");
    assert_eq!(rules(next)?, rules(former)?, "the new server has the rules of the former one");

    define(None)?;
    shop.converge().await?;
    let status = shop.controllers_until(|status| status.machines.len() == 1).await?;
    assert_eq!(status.leader.as_ref().map(Name::as_ref), Some("web"), "{status:?}");
    Ok(())
}

#[tokio::test]
async fn a_controller_goes_on_and_keeps_the_lead_when_its_machine_gets_another_name() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("called").await?.with_shared_state().await?;
    let [machine] = &shop.machines;
    shop.define(&json!([]), &json!({}))?;
    shop.install_controller(machine).await?;
    let process = || machine.exec(&["systemctl", "show", "--property=MainPID", &shop.controller_unit()]);
    let (elected, started) = (shop.leadership().await?, process()?);

    let renamed = with(machine.declaration(), &json!({ "id": "machine:edge", "aliases": ["machine:web"] }));
    shop.define(&json!([]), &json!({ "machines": [renamed] }))?;
    shop.converge().await?;
    let applied = Timestamp::now();
    let status = shop.controllers_until(|status| has_reported(status, "edge", applied)).await?;
    assert_eq!((status.leader.as_ref().map(Name::as_ref), status.machines.len()), (Some("edge"), 1), "{status:?}");
    assert_eq!((shop.leadership().await?, process()?), (elected, started), "the controller neither restarted nor lost the lead");
    Ok(())
}
