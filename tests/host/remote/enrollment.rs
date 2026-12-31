use core::assert_matches;
use std::io;
use std::path::Path;

use jiff::Timestamp;
use sysexits::ExitCode;
use zirbana::literal;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Upkeep, environment};
use zirbana_deployment::controller::update::Request;
use zirbana_deployment::controller::{ControllerReport, Status};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_filesystem::digest;

use crate::support::Invocation;
use crate::support::deployment::{ASSETS, CHECKSUMS, Deployment, asset};
use crate::support::machines::Machine;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn installed<const MACHINES: usize>(shop: &Deployment<MACHINES>) -> io::Result<[(String, String); MACHINES]> {
    const LINK: &str = r#"stat --format=%.9Y "$0" && readlink "$0""#;
    let link = EngineHome::System.path(Location::Controllers).join(&shop.project.name).join("current").display().to_string();
    shop.machines.each_ref().try_map(|machine| {
        let shown = machine.exec(&["sh", "-c", LINK, &link])?;
        let (moved, engine) = shown.split_once('\n').ok_or_else(|| io::Error::other(format!("no installed engine on {}: {shown:?}", machine.name())))?;
        Ok((moved.to_owned(), engine.to_owned()))
    })
}

fn refusal<'status>(status: &'status Status, on: &Machine) -> Option<&'status str> {
    if let ControllerReport::Reported { engine, .. } = &status.machines.get(on.name())?.report { engine.trial.as_ref()?.refusal.as_deref() } else { None }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn engine_running(folder: &Path, command: &str) -> Outcome {
    let (asset, program) = (asset()?, format!("#!/bin/sh\n{command}\n"));
    fs_err::create_dir(folder)?;
    fs_err::write(folder.join(CHECKSUMS), format!("{}  {asset}\n", hex::encode(digest(program.as_bytes())?)))?;
    Ok(fs_err::write(folder.join(asset), program)?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_engine_that_fails_replaces_nothing_a_good_one_goes_to_the_leader_last_and_an_installation_takes_the_others_along() -> Outcome {
    const REASON: &str = "this engine reads no state";
    const INSTALL: &[&str] = &["controller", "install", "production", "machine:web", "--credentials", "/root/controller.env"];
    const UPDATE: &[&str] = &["controller", "update", "production"];
    let shop = Deployment::on("engines", ["edge", "web"]).await?.with_shared_state().await?;
    let [leader, standby] = &shop.machines;
    shop.declare(&shop.backend().environments(shop.production()))?;
    shop.install_controller(leader).await?;
    shop.install_controller(standby).await?;
    let (first, elected) = (installed(&shop)?, shop.leadership().await?);

    let failing = shop.path("failing");
    engine_running(&failing, &format!("echo '{REASON}' >&2\nexit 1"))?;
    shop.engine(UPDATE).env(ASSETS, &failing).text().await?;
    let status = shop.controllers_until(|status| refusal(status, standby).is_some()).await?;
    assert_matches!((refusal(&status, standby), refusal(&status, leader)), (Some(reason), None) if reason.contains(REASON), "{status:?}");
    assert_eq!((installed(&shop)?, shop.leadership().await?), (first.clone(), elected), "the engine that was refused replaced nothing");

    shop.engine(INSTALL).env(ASSETS, &failing).refused(ExitCode::Unavailable).await?;
    shop.reported(standby.name(), Timestamp::now()).await?;
    let engines = first.map(|(_, engine)| engine);
    let returned = installed(&shop)?;
    assert_eq!(returned.each_ref().map(|(_, engine)| engine), engines.each_ref(), "the former engine works again after an installation whose service did not start");

    let requested = |status: &Status, on: &Machine| status.machines.get(on.name())?.requested.clone();
    let are_updated = |status: &Status, former: &[(String, String); 2]| {
        let has_moved = installed(&shop).is_ok_and(|installed| installed.iter().zip(former).all(|((moved, _), (before, _))| moved > before));
        has_moved && shop.machines.iter().all(|machine| requested(status, machine) == Some(Request::Fulfilled))
    };
    shop.declare(&shop.backend().timeout("9m").environments(shop.production()))?;
    let next = shop.path("next");
    let present = leader.exec(&["sh", "-c", "echo $0", &EngineHome::System.path(Location::Engine { version: "*" }).display().to_string()])?;
    engine_running(&next, &format!("exec {} \"$@\"", present.trim()))?;
    shop.engine(UPDATE).env(ASSETS, &next).text().await?;
    shop.controllers_until(|status| are_updated(status, &returned) && status.leader.is_some()).await?;
    let updated = installed(&shop)?;
    assert_matches!(&updated, [(led, one), (stood_by, other)] if stood_by < led && !engines.contains(one) && !engines.contains(other), "{updated:?}");

    shop.declare(&shop.backend().timeout("8m").environments(shop.production()))?;
    let answer: Status = shop.engine(INSTALL).env(ASSETS, &next).answer().await?;
    assert_matches!((requested(&answer, standby), requested(&answer, leader)), (Some(Request::Fulfilled), Some(Request::Open { .. })), "{answer:?}");
    shop.controllers_until(|status| are_updated(status, &updated)).await?;
    Ok(())
}

#[tokio::test]
async fn a_silent_controller_is_named_comes_back_on_a_new_server_and_leaves_with_its_machine() -> Outcome {
    let shop = Deployment::on("replaced", ["edge", "spare", "web"]).await?.with_shared_state().await?;
    let [former, next, leader] = &shop.machines;
    let deploy = async |edge: Option<&Machine>| -> Outcome {
        let edge = edge.map(|machine| machine.called("edge").upkeep(Upkeep::new().firewall(true)));
        let production = environment("production").machines(edge).machines(leader).operators(shop.network.subnet().to_string());
        shop.deploy(&shop.backend().environments(production)).await
    };
    let rules = |machine: &Machine| machine.exec(&["nft", "list", "table", "inet", "host-firewall"]);
    let credentials = |machine: &Machine| machine.exec(&["cat", "/root/controller.env"]);
    let told = || former.exec(&["journalctl", "--no-pager", "--output=cat", "--unit", &shop.controller_unit()]);
    deploy(Some(former)).await?;
    shop.install_controller(leader).await?;
    shop.install_controller(former).await?;

    former.exec(&["systemctl", "stop", &shop.controller_unit()])?;
    let status = shop.controllers_until(|status| !status.silent.is_empty()).await?;
    assert_eq!(status.silent.keys().collect::<Vec<_>>(), [&literal!(Name, "edge")], "{status:?}");

    let stopped = told()?;
    deploy(Some(next)).await?;
    let status = shop.reported("edge", Timestamp::now()).await?;
    assert_eq!(told()?, stopped, "somebody starts the controller on the server that `edge` has left");
    assert!(status.silent.is_empty(), "{status:?}");
    assert_eq!(credentials(next)?, credentials(leader)?, "the new server has the credentials of the leader");
    assert_eq!(rules(next)?, rules(former)?, "the new server has the rules of the former one");

    deploy(None).await?;
    let status = shop.controllers_until(|status| status.machines.len() == 1).await?;
    assert_eq!(status.leader, Some(literal!(Name, "web")), "{status:?}");
    Ok(())
}
