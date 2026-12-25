use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use zirbana::app::process::{Restart, Start, Supervision};
use zirbana::daemon::{CommandLine, Daemon, Program, Scope};
use zirbana::errors::{InvalidValue, Refusal};
use zirbana_deployment::machines::daemons::{manager, resolve_programs, service};
use zirbana_machine::Machine;
use zirbana_machine::files::Entry;
use zirbana_placement::resources::{Os, resolved};
use zirbana_placement::services::NativeNames;
use zirbana_project_tests::decode;
use zirbana_service_manager::{Manager, ServiceManager};

// --- [FIXTURES] ------------------------------------------------------------------------

type Resolved = Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>;

fn daemons(rows: &str) -> Result<Vec<Resolved>, Box<dyn Error>> {
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[{rows}]}}}}"#))?;
    Ok(resolved(&document, Os::Linux, &NativeNames::default()).map_err(|refusals| refused(&refusals))?.daemons)
}

fn refused(refusals: &NEVec<Refusal>) -> String { refusals.first().to_string() }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn scoped_lookup_changes_only_bare_programs_already_present_on_the_host() -> Result<(), Box<dyn Error>> {
    let stated = daemons(
        r#"{"id":"daemon:system-job","command":["syncd","--watch"],"scope":"system"},
           {"id":"daemon:user-job","command":["syncd","600"]},
           {"id":"daemon:absolute","command":["/opt/sync/syncd","absolute"]},
           {"id":"daemon:uploaded","command":["syncd","uploaded"],"binary":{"file":"./bin/syncd"}}"#,
    )?;
    let found = BTreeMap::from([((Scope::User, "syncd".to_owned()), PathBuf::from("/usr/bin/syncd")), ((Scope::System, "syncd".to_owned()), PathBuf::from("/usr/sbin/syncd"))]);
    let written = resolve_programs(stated, &found).map_err(|refusals| refused(&refusals))?;
    let commands = written.iter().map(|located| (located.id.name().as_ref(), &located.command)).collect::<BTreeMap<_, _>>();
    let command = |program: &str, argument: &str| Ok::<_, InvalidValue>(CommandLine { program: program.parse::<Program>()?, arguments: vec![argument.to_owned()] });
    let want = [
        ("system-job", command("/usr/sbin/syncd", "--watch")?),
        ("user-job", command("/usr/bin/syncd", "600")?),
        ("absolute", command("/opt/sync/syncd", "absolute")?),
        ("uploaded", command("syncd", "uploaded")?),
    ];
    assert_eq!(commands, want.iter().map(|(name, line)| (*name, line)).collect());
    Ok(())
}

#[test]
fn units_name_no_engine_version_so_an_upgrade_leaves_a_probed_daemon_running() -> Result<(), Box<dyn Error>> {
    let home = Path::new("/home/dev");
    let services = ServiceManager { manager: Manager::Systemd, ..manager(Machine::Local, home) };
    for daemon in daemons(
        r#"{"id":"daemon:sync","command":["/opt/sync/sync"],"scope":"system","keep":{"ready":{"tcp":9100,"within":"30s"}}},
           {"id":"daemon:relay","command":["/opt/relay/relay"],"keep":{"ready":{"exec":["test","-e","/run/relay"],"within":"30s"}}}"#,
    )? {
        let files = services.files(&service("zirbana.tools.local.", &daemon, home, home))?;
        let written = files.values().filter_map(|entry| if let Entry::File(bytes) = entry { Some(String::from_utf8_lossy(bytes)) } else { None }).collect::<String>();
        assert!(written.contains(r#"/engine/current/zirbana" "internal" "ready" "#), "{written}");
        assert!(!written.contains(env!("CARGO_PKG_VERSION")), "{written}");
    }
    Ok(())
}
