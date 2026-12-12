use core::str::Utf8Error;
use std::collections::BTreeMap;
use std::path::Path;

use rstest::rstest;
use zirbana_document::{DocumentError, Name, Os, Refusal, Scope};
use zirbana_plan::{EngineHome, Resources, resolved};
use zirbana_supervisor::{File, SupervisorError, files, prefixed, timer};

use crate::document::decode;

// --- [TYPES] ---------------------------------------------------------------------------

type Outcome = Result<(), Failure>;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Plan(#[from] SupervisorError),
    #[error(transparent)]
    Text(#[from] Utf8Error),
    #[error("{count} files rendered where one property list is wanted")]
    Rendered { count: usize },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn listed(rendered: &[Vec<u8>], snapshot: &str) -> Outcome {
    match rendered {
        [list] => {
            let text = core::str::from_utf8(list)?.replace(concat!("/engine/", env!("CARGO_PKG_VERSION"), "/"), "/engine/<version>/");
            insta::with_settings!({ prepend_module_to_snapshot => false }, { insta::assert_snapshot!(snapshot, text) });
            Ok(())
        }
        other => Err(Failure::Rendered { count: other.len() }),
    }
}

#[rstest]
#[case::user_daemon_of_its_command_alone(r#"{"id":"daemon:sync","command":["/opt/sync/sync","--watch"]}"#, "launchd-user-defaults")]
#[case::user_daemon_of_every_field_launchd_honors(
    concat!(
        r#"{"id":"daemon:sync","command":["/opt/sync/sync","--from","a&b<c>",""],"#,
        r#""env":{"QUERY":"a&b<c>d\"e'f","CR":"a\rb","A_B":"1","PATH":"/opt/bin","lower":"2"},"cwd":"/srv/sync","limits":{"files":4096},"#,
        r#""logs":{"maxSize":"1GiB"},"keep":{"restart":"always","stop":{"within":"1s 1us"}}}"#
    ),
    "launchd-user-every-field"
)]
#[case::system_daemon_started_by_hand_as_a_user(
    r#"{"id":"daemon:sync","command":["/opt/sync/sync"],"scope":"system","user":"backup","keep":{"start":"manual","restart":"never"}}"#,
    "launchd-system-as-a-user"
)]
fn daemon_renders_one_property_list_of_every_field_it_states(#[case] row: &str, #[case] snapshot: &str) -> Outcome {
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[{row}]}}}}"#))?;
    let Resources { containers: _, daemons, instances: _ } = resolved(&document, Os::Macos).map_err(SupervisorError::Refused)?;
    let prefix = prefixed(&document.backend, &Name::try_new("local")?);
    let rendered = daemons.iter().map(|wanted| files(Os::Macos, &prefix, wanted, Path::new("/Users/dev"))).collect::<Result<Vec<_>, _>>()?;
    listed(&rendered.into_iter().flat_map(BTreeMap::into_values).map(|file| file.bytes).collect::<Vec<_>>(), snapshot)
}

#[rstest]
#[case::user_agent_of_a_home(Scope::User, "launchd-timer-user")]
#[case::system_daemon_of_a_machine(Scope::System, "launchd-timer-system")]
fn timer_renders_one_calendar_list_that_logs_into_its_engine_folder(#[case] scope: Scope, #[case] snapshot: &str) -> Outcome {
    listed(&timer(Os::Macos, EngineHome::new(scope, Path::new("/Users/dev")))?.into_values().map(|file: File| file.bytes).collect::<Vec<_>>(), snapshot)
}
