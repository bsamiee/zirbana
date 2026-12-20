use core::num::NonZero;
use std::collections::BTreeSet;
use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use oci_spec::image::Arch;
use zirbana_document::definition::Document;
use zirbana_document::environment::Environment;
use zirbana_document::error::{By, Field, Refusal, Subject, grouped};
use zirbana_document::host::paths::{EngineHome, Location};
use zirbana_document::host::{Os, Scope, Supervisor};
use zirbana_document::identity::{Id, Kind};
use zirbana_document::local::Daemon;
use zirbana_document::names::Name;
use zirbana_document::process::{Keep, Ready, Restart, Start};
use zirbana_ssh::connection::Connection;
use zirbana_ssh::exec::Privilege;
use zirbana_supervisor::SupervisorError;
use zirbana_supervisor::endpoint::{Endpoint, discover_programs, install_executable};
use zirbana_supervisor::housekeeping::{Install, housekeeping};
use zirbana_supervisor::jobs::{prefixed, resolve_programs};

use crate::DeploymentError;
use crate::session::VERSION;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn install(connection: &Connection, machine: &Id<{ Kind::Machine }>, executable: &Path) -> Result<PathBuf, DeploymentError> {
    let (home, architecture) = destination(connection, machine).await?;
    engine(connection, machine, &home, &architecture, Scope::System, executable).await
}

pub(super) fn dependencies(environment: &Name, daemons: &[Daemon<Keep<Start, Restart, NonZero<u16>>, Scope, Id<{ Kind::Machine }>>]) -> Result<(), DeploymentError> {
    let placements = grouped::<_, _, BTreeSet<_>>(daemons.iter().map(|daemon| ((&daemon.on, &daemon.id), [daemon.scope])));
    let duplicates = daemons
        .iter()
        .duplicates_by(|daemon| (daemon.on.name(), daemon.id.name()))
        .map(|daemon| Refusal::Duplicate { subject: Subject::from(&daemon.id), by: NEBTreeSet::new(Subject::from(&daemon.on)) });
    let dependencies = daemons.iter().flat_map(|daemon| {
        daemon.after.iter().filter_map(|after| match placements.get(&(&daemon.on, after)) {
            Some(scopes) if scopes.contains(&daemon.scope) => None,
            Some(_) => Some(Refusal::Unhonored { subject: Subject::from(&daemon.id).into(), field: Field::After, by: By::Supervisor(Supervisor::Systemd), within: Subject::from(&daemon.on).into() }),
            None => Some(Refusal::Unresolved { subject: Subject::from(&daemon.id), names: Subject::from(after), within: Subject::from(&daemon.on).into() }),
        })
    });
    NEVec::try_from_vec(duplicates.chain(dependencies).collect()).map_or(Ok(()), |refusals| Err(DeploymentError::Refused { refusals, environment: Some(environment.clone()) }))
}

pub(super) async fn reconcile(
    connection: &Connection,
    document: &Document,
    environment: &Environment,
    machine: &Id<{ Kind::Machine }>,
    daemons: &[Daemon<Keep<Start, Restart, NonZero<u16>>, Scope, Id<{ Kind::Machine }>>],
    bound: NonZero<usize>,
    executable: &Path,
) -> Result<(), DeploymentError> {
    let environment = environment.id.name();
    let prefix = prefixed(&document.backend, environment);
    let subject = Subject::from(machine);
    let refused = |refusals| DeploymentError::Refused { refusals, environment: Some(environment.clone()) };
    let wanted = daemons.iter().filter(|daemon| daemon.on == *machine).map(|daemon| Daemon { on: (), ..daemon.clone() }).collect::<Vec<_>>();
    let (home, architecture) = destination(connection, machine).await?;
    let on = Endpoint::Machine(connection);
    let (found, seen) = tokio::join!(discover_programs(on, Os::Linux.default_path(), &wanted, bound), async {
        zirbana_supervisor::jobs::recover(on, &home, &prefix, bound).await?;
        zirbana_supervisor::jobs::observe(on, &home, &prefix, &wanted, bound).await
    });
    let (found, seen) = match (found, seen) {
        (Ok(found), Ok(seen)) => Ok((found, seen)),
        (Err(errors), Ok(_)) | (Ok(_), Err(errors)) => Err(errors),
        (Err(mut errors), Err(failed)) => {
            errors.extend(failed);
            Err(errors)
        }
    }?;
    let wanted = resolve_programs(wanted, &found, &subject).map_err(refused)?;
    let plan = zirbana_supervisor::jobs::plan(Os::Linux, &prefix, &home, &wanted, &seen, &subject).map_err(|failures| match failures.as_ref().as_slice() {
        [SupervisorError::Refused(refusals)] => refused(refusals.clone()),
        _ => failures.into(),
    })?;
    let needed = wanted.iter().filter_map(|daemon| matches!(daemon.keep.ready, Some(Ready::Probe { .. })).then_some(daemon.scope)).collect::<BTreeSet<_>>();
    let failures = stream::iter(needed).filter_map(async |scope| engine(connection, machine, &home, &architecture, scope, executable).await.err()).collect::<Vec<_>>().await;
    NEVec::try_from_vec(failures).map_or(Ok(()), |errors| Err(DeploymentError::observations(errors)))?;

    Ok(plan.apply(on, &home, bound).await?)
}

async fn destination(connection: &Connection, machine: &Id<{ Kind::Machine }>) -> Result<(PathBuf, Arch), DeploymentError> {
    let answered = connection.exec(["sh", "-c", r#"printf '%s\n' "$HOME"; exec uname -sm"#], &[], Privilege::Login).await?;
    let unsupported =
        || DeploymentError::Unsupported { target: machine.name().clone(), reason: format!("needs a Linux home and a released engine architecture, got {:?}", String::from_utf8_lossy(&answered)) };
    let (home, platform) = core::str::from_utf8(&answered).ok().and_then(|text| text.split_once('\n')).ok_or_else(unsupported)?;
    let architecture = match platform.trim_ascii().strip_prefix("Linux ").ok_or_else(unsupported)? {
        "x86_64" => Arch::Amd64,
        "aarch64" => Arch::ARM64,
        architecture => Arch::from(architecture),
    };
    let home = PathBuf::from(home);
    home.is_absolute().then_some((home, architecture)).ok_or_else(unsupported)
}

async fn engine(connection: &Connection, machine: &Id<{ Kind::Machine }>, home: &Path, architecture: &Arch, scope: Scope, executable: &Path) -> Result<PathBuf, DeploymentError> {
    const ACQUIRE: &str = r#"
        set -e
        path=$1 version=$2 release=$3
        mkdir -p -- "${path%/*}"
        staged=$(mktemp "${path%/*}/.engine.XXXXXX")
        trap 'rm -f -- "$staged"' EXIT
        trap 'exit 1' HUP INT TERM
        if command -v zirbana >/dev/null && test "$(zirbana --version)" = "zirbana $version"; then
            cp -- "$(command -v zirbana)" "$staged"
        else
            curl --fail --silent --show-error --location --output "$staged" "$release"
        fi
        chmod 755 "$staged"
        mv -fT -- "$staged" "$path"
    "#;
    let (local, cpu) = match architecture {
        Arch::Amd64 => ("x86_64", "x64"),
        Arch::ARM64 => ("aarch64", "arm64"),
        other => return Err(DeploymentError::Unsupported { target: machine.name().clone(), reason: format!("no engine release for {other}") }),
    };
    let on = Endpoint::Machine(connection);
    let scoped = EngineHome::new(scope, home);
    let copy = scoped.path(Location::Engine { version: VERSION });
    let privilege = match scope {
        Scope::User => Privilege::Login,
        Scope::System => Privilege::Root,
    };
    let test = [OsStr::new("sh"), OsStr::new("-c"), OsStr::new(r#"test -f "$1" && test -x "$1""#), OsStr::new("sh"), copy.as_os_str()];
    let present = connection.run(test, &[], privilege).await?;
    match present.status {
        0 => (),
        1 if cfg!(target_os = "linux") && local == env::consts::ARCH => install_executable(on, scope, executable, &copy).await?,
        1 => {
            let repository = env!("CARGO_PKG_REPOSITORY");
            let asset = format!("{repository}/releases/download/v{VERSION}/zirbana-linux-{cpu}");
            let arguments = ["sh", "-c", ACQUIRE, "sh"].iter().map(OsStr::new).chain([copy.as_os_str(), OsStr::new(VERSION), OsStr::new(&asset)]);
            connection.exec(arguments, &[], privilege).await?;
        }
        _ => drop(present.require_success(connection.host(), || format!("test -x {}", copy.display()))?),
    }
    zirbana_supervisor::jobs::recover(on, home, &housekeeping(scoped), NonZero::<usize>::MIN).await?;
    let install = Install::observe(on, scoped, false).await?;
    install.timer.apply(on, home).await?;
    Ok(copy)
}
