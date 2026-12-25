use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::PathBuf;

use nonempty_collections::NEVec;
use zirbana::app::process::Supervision;
use zirbana::daemon::{CommandLine, Daemon, Program};
use zirbana::errors::{InvalidValue, Refusal};
use zirbana_deployment::machines::daemons::resolve_programs;
use zirbana_placement::resources::{Os, resolved};
use zirbana_placement::services::NativeNames;
use zirbana_project_tests::decode;
use zirbana_service_manager::supervision::{Restart, Scope, Start};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) type Resolved = Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>;

pub(crate) fn daemons(rows: &str) -> Result<Vec<Resolved>, Box<dyn Error>> {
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
