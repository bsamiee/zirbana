use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::env;
use std::path::Path;

use proptest::test_runner::{Config, TestCaseError};
use proptest::{prop_assert_eq, property_test};
use rstest::rstest;
use tempfile::TempDir;
use tokio::runtime::Builder;
use zirbana_filesystem::replace;
use zirbana_lima::configuration::Provision;
use zirbana_lima::instances::Status;
use zirbana_lima::{Change, Configuration, Lima, LimaError};
use zirbana_machine::MachineError;

use crate::configuration::configuration;

// --- [FIXTURES] ------------------------------------------------------------------------

const LIMACTL: &str = r#"
case "$refused" in *" $1 "*) echo "$1 refused" >&2; exit 19 ;; esac
machine="$LIMA_HOME/linux"
case "$*" in
    "start "*" -") mkdir -p "$machine" && cat >"$machine/lima.yaml" && : >"$machine/disk" && : >"$machine/running" ;;
    "start "*) : >"$machine/running" ;;
    "stop "*) rm "$machine/running" ;;
    "edit "*) test ! -e "$machine/running" || { echo "edit needs a stopped machine" >&2; exit 1; } ;;
    "list "*) test -e "$machine/running" && status=Running || status=Stopped; echo "{\"status\":\"$status\",\"errors\":[]}" ;;
esac
"#;

fn lima(home: &Path, refused: &str) -> Result<Lima, Box<dyn Error>> {
    let program = home.join("limactl");
    replace(&program, 0o755, format!("#!/bin/sh\nrefused=' {refused} '\n{LIMACTL}").as_bytes())?;
    Ok(Lima::new(program, home.join("machines"), &env::var_os("PATH").ok_or("a shell needs a search path")?)?)
}

fn answers(refusal: LimaError) -> Vec<String> {
    match refusal {
        LimaError::Restart { failure, restart } => [*failure, *restart].into_iter().flat_map(answers).collect(),
        LimaError::Machine(MachineError::Command { source, .. }) => vec![source.stderr],
        other => vec![other.to_string()],
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test(config = Config::with_cases(24))]
fn a_machine_made_from_a_configuration_needs_no_change_until_its_disk_or_lima_is_gone(#[strategy = configuration()] wanted: Configuration) {
    let made = async {
        let home = TempDir::with_prefix("a=b")?;
        let lima = lima(home.path(), "")?;
        lima.apply("linux", &wanted, &wanted.change("linux", lima.instance("linux").await?.as_ref())?).await?;
        let change = wanted.change("linux", lima.instance("linux").await?.as_ref())?;
        lima.stop("linux").await?;
        fs_err::remove_file(home.path().join("machines/linux/disk"))?;
        let status = lima.instance("linux").await?.map(|held| held.status);
        fs_err::remove_file(home.path().join("limactl"))?;
        assert_matches!(lima.instance("linux").await, Err(LimaError::NotInstalled { instance, .. }) if instance == "linux");
        Ok::<_, Box<dyn Error>>((change, status))
    };
    let made = Builder::new_current_thread().enable_all().build()?.block_on(made).map_err(|failure| TestCaseError::fail(failure.to_string()))?;
    prop_assert_eq!(made, (Change::Unchanged, Some(Status::Uninitialized)));
}

#[rstest]
#[case::nothing(Some(true), "", &[], Some(Status::Running))]
#[case::a_creation_before_it_read_the_configuration(None, "start", &["start refused"], None)]
#[case::an_edit(Some(true), "edit", &["edit refused"], Some(Status::Running))]
#[case::an_edit_of_a_stopped_machine(Some(false), "edit", &["edit refused"], Some(Status::Stopped))]
#[case::an_edit_and_the_start_after_it(Some(true), "edit start", &["edit refused", "start refused"], Some(Status::Stopped))]
#[tokio::test]
async fn a_machine_that_ran_runs_and_limas_words_are_told_when_lima_refuses(
    #[case] was_running: Option<bool>,
    #[case] refused: &str,
    #[case] want: &[&str],
    #[case] ended: Option<Status>,
) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let willing = lima(home.path(), "")?;
    if let Some(is_running) = was_running {
        willing.apply("linux", &Configuration::default(), &Change::Create).await?;
        if !is_running {
            willing.stop("linux").await?;
        }
    }
    let script = "x".repeat(if was_running.is_some() { 1 } else { 1 << 20 });
    let wanted = Configuration { cpus: NonZero::new(3), provision: vec![Provision::System { script }], ..Configuration::default() };
    let change = wanted.change("linux", willing.instance("linux").await?.as_ref())?;
    let outcome = lima(home.path(), refused)?.apply("linux", &wanted, &change).await;
    lima(home.path(), "")?;
    let held = willing.instance("linux").await?.map(|held| held.status);
    assert_eq!((outcome.err().map(answers).unwrap_or_default(), held), (want.iter().map(|&answer| answer.to_owned()).collect(), ended));
    Ok(())
}
