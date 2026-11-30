use core::assert_matches;
use core::num::NonZero;
use core::str::Utf8Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana_document::{DocumentError, Name, Os, Refusal, Scope, Subject};
use zirbana_plan::folder::EngineHome;
use zirbana_plan::{Resources, resolved};
use zirbana_planner::PlannerError;
use zirbana_planner::supervisor::{Act, Change, File, Observed, Shown, Status, files, planned, prefixed, timer};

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
    Plan(#[from] PlannerError),
    #[error(transparent)]
    Text(#[from] Utf8Error),
    #[error("a case meant to plan fails, first {}", .0.first())]
    Planned(NEVec<PlannerError>),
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
    let Resources { containers: _, daemons, instances: _ } = resolved(&document, Os::Macos).map_err(|refusals| PlannerError::Plan(zirbana_plan::PlanError::Refused(refusals)))?;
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

fn bounded(held: BTreeMap<PathBuf, Vec<u8>>, wanted: &[zirbana_document::Daemon<zirbana_plan::Keep, Scope>], prefix: &str) -> Result<Vec<Act>, Failure> {
    let running = Shown { status: Status::Running { pid: const { NonZero::new(4_242).unwrap() } }, reload: false, drop_ins: Vec::new() };
    let observed = Observed { held, loaded: BTreeMap::from([(("zirbana.tools.local.sync".to_owned(), Scope::User), running)]), ..Observed::default() };
    let stages = planned(Os::Macos, prefix, Path::new("/Users/dev"), wanted, &observed, &Subject::Local).map_err(Failure::Planned)?;
    Ok(stages.into_iter().flatten().map(|Change { name: _, scope: _, act, upload: _, ready: _ }| act).collect())
}

#[rstest]
#[case::stated("<key>ExitTimeOut</key><integer>45</integer>", Duration::from_secs(46))]
#[case::zero_which_launchd_reads_as_no_limit("<key>ExitTimeOut</key><integer>0</integer>", Duration::from_secs(11))]
#[case::text("<key>ExitTimeOut</key><string>45</string>", Duration::from_secs(11))]
#[case::absent("<key>Label</key><string>zirbana.tools.local.sync</string>", Duration::from_secs(11))]
fn reload_waits_the_time_its_held_list_states_and_a_second_more(#[case] entries: &str, #[case] want: Duration) -> Outcome {
    let document = decode(r#"{"schema":"<version>","backend":"tools","local":{"daemons":[{"id":"daemon:sync","command":["/opt/sync/sync"]}]}}"#)?;
    let Resources { containers: _, daemons, instances: _ } = resolved(&document, Os::Macos).map_err(|refusals| PlannerError::Plan(zirbana_plan::PlanError::Refused(refusals)))?;
    let list = format!(r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>{entries}</dict></plist>"#);
    let held = BTreeMap::from([(PathBuf::from("/Users/dev/Library/LaunchAgents/zirbana.tools.local.sync.plist"), list.into_bytes())]);
    let acts = bounded(held, &daemons, &prefixed(&document.backend, &Name::try_new("local")?))?;
    assert_matches!(acts.as_slice(), [Act::Reload { files: _, within }] if *within == want, "{entries}: {acts:?}");
    Ok(())
}

#[test]
fn removal_waits_the_stop_time_its_rendered_list_states_in_whole_seconds() -> Outcome {
    let document = decode(r#"{"schema":"<version>","backend":"tools","local":{"daemons":[{"id":"daemon:sync","command":["/opt/sync/sync"],"keep":{"stop":{"within":"1s 1us"}}}]}}"#)?;
    let Resources { containers: _, daemons, instances: _ } = resolved(&document, Os::Macos).map_err(|refusals| PlannerError::Plan(zirbana_plan::PlanError::Refused(refusals)))?;
    let prefix = prefixed(&document.backend, &Name::try_new("local")?);
    let rendered = daemons.iter().map(|wanted| files(Os::Macos, &prefix, wanted, Path::new("/Users/dev"))).collect::<Result<Vec<_>, _>>()?;
    let acts = bounded(rendered.into_iter().flatten().map(|(path, file)| (path, file.bytes)).collect(), &[], &prefix)?;
    assert_matches!(acts.as_slice(), [Act::Remove { paths: _, within }] if *within == Duration::from_secs(3), "a stop of 1s 1us written as 2 seconds: {acts:?}");
    Ok(())
}
