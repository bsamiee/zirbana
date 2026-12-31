use std::collections::BTreeMap;
use std::path::PathBuf;

use zirbana::daemon::CommandLine;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Daemon, backend, binary, daemon, local};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::machines::daemons::resolve_programs;
use zirbana_placement::placement::Intent;
use zirbana_placement::resources::Resources;
use zirbana_placement::services::NativeNames;
use zirbana_project_tests::document;
use zirbana_service_manager::supervision::{Manager, Scope};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn supervised(daemons: impl IntoIterator<Item = Daemon>) -> Outcome<Resources> {
    let document = document(&backend("tools").local(local().daemons(daemons)))?;
    Ok(Intent::local(&document, Manager::Systemd, &NativeNames::default()).map_err(DeploymentError::from)?.resources)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn scoped_lookup_changes_only_bare_programs_already_present_on_the_host() -> Outcome {
    let stated = supervised([
        daemon("system-job", ["syncd", "--watch"]).scope(zirbana_declarations::Scope::System),
        daemon("user-job", ["syncd", "600"]),
        daemon("absolute", ["/opt/sync/syncd", "absolute"]),
        daemon("uploaded", ["syncd", "uploaded"]).binary(binary("./bin/syncd")),
    ])?;
    let program = |path: &str| BTreeMap::from([("syncd".to_owned(), PathBuf::from(path))]);
    let (daemons, refusals) = resolve_programs(stated.daemons, &BTreeMap::from([(Scope::User, program("/usr/bin/syncd")), (Scope::System, program("/usr/sbin/syncd"))]));
    assert_eq!(refusals, BTreeMap::new());
    let commands = daemons.into_iter().map(|daemon| (daemon.id, daemon.command)).collect::<BTreeMap<_, _>>();
    let want = [
        ("daemon:system-job", "/usr/sbin/syncd", "--watch"),
        ("daemon:user-job", "/usr/bin/syncd", "600"),
        ("daemon:absolute", "/opt/sync/syncd", "absolute"),
        ("daemon:uploaded", "syncd", "uploaded"),
    ];
    let commands_by_id = want.into_iter().map(|(id, program, argument)| Ok((id.parse()?, CommandLine { program: program.parse()?, arguments: vec![argument.to_owned()] })));
    assert_eq!(commands, commands_by_id.collect::<Result<BTreeMap<_, _>, zirbana::errors::InvalidValue>>()?);
    Ok(())
}
