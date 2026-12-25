use core::assert_matches;
use core::error::Error;
use std::collections::BTreeMap;
use std::io;

use oci_spec::distribution::Reference;
use serde::Deserialize;
use serde_json::json;
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::process::Command;
use zirbana::decoding::read;
use zirbana_docker_tests::Object;

use crate::support::machine::{Machine, routed, with};
use crate::support::registry::started;
use crate::support::{own, succeeded, unique};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct Refused {
    failures: Vec<String>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn define(machine: &Machine, registry: Option<&Reference>) -> io::Result<()> {
    let site = json!({ "id": "app:web", "source": { "files": { "folder": "public" } }, "processes": { "serve": {} } });
    let registry = registry.map(|repository| format!("{}/{}", repository.registry(), repository.repository()));
    machine.define(&json!([site]), &with(routed("app:web/process:serve"), &json!({ "registry": registry })))
}

async fn write(checkout: &TempDir, page: &str) -> Result<(), Box<dyn Error>> {
    Command::new("git").args(["init", "--quiet"]).arg(checkout.path()).status().await?.exit_ok()?;
    fs_err::create_dir_all(checkout.path().join("public"))?;
    Ok(fs_err::write(checkout.path().join("public/index.html"), page)?)
}

async fn released(machine: &Machine) -> Result<String, Box<dyn Error>> { Ok(machine.state().await?.applied().ok_or("no release is applied")?.revision.id.to_string()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_registry_gives_a_runner_without_the_source_a_saved_build_and_an_older_release() -> Result<(), Box<dyn Error>> {
    let (machine, repository, first) = (Machine::start("build-registry").await?, started().await?, unique("page"));
    own(&machine.docker, &[Object::Image(&format!("{}/{}", repository.registry(), repository.repository()))])?;
    define(&machine, Some(&repository))?;
    write(&machine.author, &first).await?;
    machine.saved(&["plan", "production"]).await?;
    succeeded(machine.replayed().await?)?;
    assert_eq!(machine.served("example.org").await?, first);

    let release = released(&machine).await?;
    for page in [unique("page"), unique("page")] {
        write(&machine.author, &page).await?;
        machine.converge().await?;
        assert_eq!(machine.served("example.org").await?, page);
    }
    succeeded(machine.elsewhere(&["rollback", "production", "--to", &release, "--apply"]).output().await?)?;
    assert_eq!(machine.served("example.org").await?, first, "the machine let go of this image two releases ago");
    Ok(())
}

#[tokio::test]
async fn without_a_registry_a_runner_builds_a_saved_plan_from_the_reviewed_source_alone() -> Result<(), Box<dyn Error>> {
    let (machine, page) = (Machine::start("build-capture").await?, unique("page"));
    define(&machine, None)?;
    write(&machine.author, &page).await?;
    write(&machine.runner, &unique("page")).await?;
    machine.saved(&["plan", "production"]).await?;
    let refused = machine.replayed().await?;
    let reason = String::from_utf8_lossy(&refused.stderr);
    assert_eq!((ExitCode::try_from(refused.status), reason.contains("app:web")), (Ok(ExitCode::DataErr), true), "{reason}");
    assert_eq!(machine.running().await?, BTreeMap::new(), "nobody reviewed the page of the runner");

    write(&machine.runner, &page).await?;
    succeeded(machine.replayed().await?)?;
    assert_eq!(machine.served("example.org").await?, page);
    Ok(())
}

#[tokio::test]
async fn a_rollback_serves_the_image_its_machine_kept_and_says_why_an_older_one_is_gone() -> Result<(), Box<dyn Error>> {
    let (machine, [first, second, third]) = (Machine::start("build-rollback").await?, [(); 3].map(|()| unique("page")));
    define(&machine, None)?;
    write(&machine.author, &first).await?;
    machine.converge().await?;
    let oldest = released(&machine).await?;
    for page in [&second, &third] {
        write(&machine.author, page).await?;
        machine.converge().await?;
    }

    let refusing = async { Ok(machine.engine(&["rollback", "production", "--to", &oldest, "--apply", "--json"]).output().await?) };
    let (refused, changed) = machine.changes(refusing).await?;
    let Refused { failures } = read(&refused.stdout).map_err(|error| format!("{error}: {}", String::from_utf8_lossy(&refused.stderr)))?;
    assert_matches!(&failures[..], [reason] if reason.contains("app:web") && reason.contains("`registry`"));
    assert_eq!((refused.status.success(), changed, machine.served("example.org").await?), (false, Vec::new(), third));

    succeeded(machine.engine(&["rollback", "production", "--apply"]).output().await?)?;
    assert_eq!(machine.served("example.org").await?, second);
    Ok(())
}
