use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::path::PathBuf;

use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use tokio::time::timeout;
use zirbana_filesystem::{existing, replace};
use zirbana_lima::{Lima, LimaError, Requirement, RequirementState, Status, Template};
use zirbana_terminal::process::{CommandError, ExitStatus};

use crate::{LIMIT, RUNNING};

// --- [FIXTURES] ------------------------------------------------------------------------

const LIMACTL: &str = r#"
case "$1" in
    list)
        test ! -e "$LIMA_HOME/listing" || cat "$LIMA_HOME/listing"
        test ! -e "$LIMA_HOME/next" || mv "$LIMA_HOME/next" "$LIMA_HOME/listing" ;;
    template) cat ;;
    create) mkdir "$LIMA_HOME/linux" && cat >"$LIMA_HOME/linux/lima.yaml" ;;
    watch) ;;
    *) all="$*" && echo "${all%% --log-level*}" >>"$LIMA_HOME/calls" ;;
esac
"#;

#[derive(Debug, Clone, Copy)]
struct State {
    status: &'static str,
    agent: u32,
    process: u32,
    event: &'static str,
}

const STOPPED: State = State { status: "Stopped", agent: 0, process: 0, event: r#"{"status":{"exiting":true}}"# };

const DEGRADED: State = running(r#"{"status":{"running":true,"degraded":true,"errors":["no guest agent"]}}"#);

const ORPHANED: State = State { status: "Broken", agent: 0, process: 9, event: RUNNING };

const fn running(event: &'static str) -> State { State { status: "Running", agent: 7, process: 7, event } }

struct Guest {
    home: TempDir,
    lima: Lima,
}

impl Guest {
    fn new(script: &str) -> Result<Self, Box<dyn Error>> {
        let home = TempDir::new_in("/tmp")?;
        let lima = Lima::new(&home.path().join("limactl"))?.with_home(home.path())?;
        let guest = Self { home, lima };
        guest.answer_with(script)?;
        Ok(guest)
    }

    async fn in_state(state: State) -> Result<Self, Box<dyn Error>> {
        let guest = Self::new(LIMACTL)?;
        guest.lima.plan("linux", LIMIT, &Template::default()).await?.apply(|_| {}).await?;
        fs_err::remove_file(guest.home.path().join("calls"))?;
        guest.report(state)?;
        Ok(guest)
    }

    fn answer_with(&self, script: &str) -> io::Result<()> { replace(&self.home.path().join("limactl"), Some(0o755), format!("#!/bin/sh\n{script}").as_bytes()) }

    fn directory(&self) -> PathBuf { self.home.path().join("linux") }

    fn listing(&self, State { status, agent, process, .. }: State) -> String {
        json!({
            "name": "linux", "dir": self.directory(), "status": status, "vmType": "vz", "hostAgentPID": agent, "driverPID": process,
            "cpus": 2, "memory": 1_u64 << 31, "disk": 1_u64 << 33, "protected": false,
            "config": { "arch": "aarch64", "os": "Linux", "vmType": "vz" }, "user": "ada", "causes": [],
        })
        .to_string()
    }

    fn report(&self, state: State) -> io::Result<()> {
        fs_err::write(self.home.path().join("listing"), self.listing(state))?;
        fs_err::write(self.directory().join("ha.pid"), state.agent.to_string())?;
        fs_err::write(self.directory().join("ha.stdout.log"), state.event)
    }

    async fn status(&self) -> Result<Option<Status>, LimaError> { Ok(self.lima.instance("linux", LIMIT).await?.map(|instance| instance.status)) }

    fn calls(&self) -> io::Result<Vec<String>> {
        let calls = existing(fs_err::read_to_string(self.home.path().join("calls")))?.unwrap_or_default();
        Ok(calls.lines().map(str::to_owned).collect())
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [OBSERVATION]

#[rstest]
#[case::its_boot_scripts_run(r#"{"status":{"sshLocalPort":2222}}"#)]
#[case::its_last_event_is_being_written(r#"{"status":{"runn"#)]
#[tokio::test]
async fn an_instance_is_asked_again_while(#[case] event: &'static str) -> Result<(), Box<dyn Error>> {
    let guest = Guest::in_state(running(event)).await?;
    assert_matches!(guest.lima.instances().await?.as_slice(), [Err(LimaError::Busy { .. })], "the first answer");
    fs_err::write(guest.home.path().join("next"), guest.listing(STOPPED))?;
    assert_eq!(guest.status().await?, Some(Status::Stopped), "the answer after the first one");
    Ok(())
}

#[tokio::test]
async fn a_program_that_never_answers_ends_at_the_limit() -> Result<(), Box<dyn Error>> {
    let guest = Guest::new("exec sleep 60")?;
    let answered = timeout(LIMIT, guest.lima.instance("linux", Duration::from_millis(100))).await?;
    assert_matches!(answered, Err(LimaError::Busy { instance, .. }) if instance == "linux");
    Ok(())
}

#[tokio::test]
async fn a_program_that_is_not_installed_is_told_apart_from_an_absent_instance() -> Result<(), Box<dyn Error>> {
    let guest = Guest::new(LIMACTL)?;
    assert_eq!(guest.status().await?, None);
    let program = guest.home.path().join("limactl");
    fs_err::remove_file(&program)?;
    assert_matches!(guest.status().await, Err(LimaError::NotInstalled { program: absent }) if absent == program);
    Ok(())
}

// --- [CHANGES]

#[rstest]
#[case::running(running(RUNNING), Status::Running, &[], &["restart"], "restart --tty=false linux")]
#[case::degraded(DEGRADED, Status::Degraded { errors: vec!["no guest agent".to_owned()] }, &["restart"], &["restart"], "restart --tty=false linux")]
#[case::stopped(STOPPED, Status::Stopped, &["start"], &["start"], "start --tty=false linux")]
#[case::orphaned(ORPHANED, Status::Orphaned, &["start"], &["start"], "start --tty=false linux")]
#[tokio::test]
async fn a_plan_runs_the_commands_its_state_and_settings_need(
    #[case] state: State,
    #[case] status: Status,
    #[case] same: &[&str],
    #[case] changed: &[&str],
    #[case] restarted: &str,
) -> Result<(), Box<dyn Error>> {
    for (cpus, want) in [(None, same), (NonZero::new(3), changed)] {
        let guest = Guest::in_state(state).await?;
        guest.lima.plan("linux", LIMIT, &Template { cpus, ..Template::default() }).await?.apply(|_| {}).await?;
        let calls = guest.calls()?;
        let commands = calls.iter().filter_map(|call| call.split(' ').next()).collect::<Vec<_>>();
        let changing = calls.iter().filter(|call| call.contains("--set")).count();
        assert_eq!((commands, changing), (want.to_vec(), usize::from(cpus.is_some())), "{state:?} with {cpus:?}: {calls:?}");
    }
    let guest = Guest::in_state(state).await?;
    assert_eq!(guest.status().await?, Some(status), "{state:?}");
    guest.lima.resume("linux", LIMIT).await?.ok_or("the instance is absent")?.with_restart().apply(|_| {}).await?;
    assert_eq!(guest.calls()?, [restarted], "{state:?} with a restart its caller asks for");
    Ok(())
}

#[tokio::test]
async fn startup_progress_reaches_the_caller_while_the_instance_starts() -> Result<(), Box<dyn Error>> {
    let guest = Guest::in_state(STOPPED).await?;
    guest.answer_with(
        r#"
        case "$1" in
            list) cat "$LIMA_HOME/listing" ;;
            watch)
                echo '{"instance":"linux","event":{"status":{}}}'
                echo '{"instance":"linux","event":{"status":{"requirementProgress":{"step":1,"total":2,"description":"SSH"}}}}'
                echo '{"instance":"linux","event":{"status":{"requirementProgress":{"step":1,"total":2,"description":"SSH","done":true}}}}'
                echo '{"instance":"linux","event":{"status":{"requirementProgress":{"step":2,"total":2,"description":"Boot scripts","failed":true}}}}'
                exec sleep 60 ;;
            start) while test ! -e "$LIMA_HOME/received"; do sleep 0.01; done ;;
        esac"#,
    )?;
    let mut requirements = Vec::new();
    let progress = |Requirement { step, state, .. }| {
        requirements.push((step, state));
        drop((step == 2).then(|| fs_err::write(guest.home.path().join("received"), [])));
    };
    let plan = guest.lima.resume("linux", LIMIT).await?.ok_or("the instance is absent")?;
    timeout(LIMIT, plan.apply(progress)).await??;
    assert_eq!(requirements, [(1, RequirementState::Pending), (1, RequirementState::Done), (2, RequirementState::Failed)]);
    Ok(())
}

// --- [REMOVAL]

#[rstest]
#[case::stopped(STOPPED, &[], "delete linux")]
#[case::running(running(RUNNING), &["stop linux"], "delete --force linux")]
#[tokio::test]
async fn an_instance_that_runs_is_shut_down_by_a_stop_and_killed_by_a_removal(#[case] state: State, #[case] stopping: &[&str], #[case] removal: &str) -> Result<(), Box<dyn Error>> {
    let guest = Guest::in_state(state).await?;
    guest.lima.stop("linux").await?;
    assert_eq!(guest.calls()?, stopping, "stopping {state:?}");
    let instance = guest.lima.instance("linux", LIMIT).await?.ok_or("the instance is absent")?;
    guest.lima.remove(&instance).await?;
    assert_eq!(guest.calls()?.last().map(String::as_str), Some(removal), "removing {state:?}");
    Ok(())
}

#[rstest]
#[case::it_ended_by_itself(STOPPED, None)]
#[case::it_runs_on(running(RUNNING), Some("no answer: connection refused\nleft alone"))]
#[tokio::test]
async fn a_refused_stop_fails_while_the_instance_runs(#[case] after: State, #[case] want: Option<&str>) -> Result<(), Box<dyn Error>> {
    let guest = Guest::in_state(running(RUNNING)).await?;
    fs_err::write(guest.home.path().join("next"), guest.listing(after))?;
    guest.answer_with(&LIMACTL.replace(
        "watch) ;;",
        r#"stop)
            echo '{"level":"error","msg":"no answer","error":"connection refused"}' >&2
            echo 'left alone' >&2
            exit 3 ;;"#,
    ))?;
    let refused = match guest.lima.stop("linux").await {
        Err(LimaError::Command(CommandError { status: ExitStatus::Exited(3), diagnostic, .. })) => Some(diagnostic),
        stopped => stopped.map(|()| None)?,
    };
    assert_eq!(refused.as_deref(), want);
    Ok(())
}
