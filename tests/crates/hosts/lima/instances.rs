use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::env;
use std::ffi::OsStr;
use std::os::unix::net::UnixListener;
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
    "start "*" -") mkdir -p "$machine" && cat >"$machine/lima.yaml" && : >"$machine/running" ;;
    "start "*) : >"$machine/running" ;;
    "stop "*) rm "$machine/running" ;;
    "edit "*) test ! -e "$machine/running" || { echo "edit needs a stopped machine" >&2; exit 1; } ;;
    "list "*) if test -e "$machine/running"; then echo '{"status":"Running"}'; else echo '{"status":"Stopped"}'; fi ;;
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
fn a_machine_made_from_a_configuration_needs_no_change(#[strategy = configuration()] stated: Configuration) {
    let past_a_pipe = Provision::System { script: "echo zirbana\n".repeat(1 << 14) };
    let wanted = Configuration { provision: [stated.provision, vec![past_a_pipe]].concat(), ..stated };
    let made = async {
        let home = TempDir::new()?;
        let lima = lima(home.path(), "")?;
        lima.apply("linux", &wanted, &wanted.change("linux", lima.instance("linux").await?.as_ref())?).await?;
        Ok::<_, Box<dyn Error>>(wanted.change("linux", lima.instance("linux").await?.as_ref())?)
    };
    let change = Builder::new_current_thread().enable_all().build()?.block_on(made).map_err(|failure| TestCaseError::fail(failure.to_string()))?;
    prop_assert_eq!(change, Change::Unchanged);
}

#[tokio::test]
async fn a_refusal_before_the_configuration_is_read_is_told_in_limas_words() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let wanted = Configuration { provision: vec![Provision::System { script: "x".repeat(1 << 20) }], ..Configuration::default() };
    let refused = lima(home.path(), "start")?.apply("linux", &wanted, &Change::Create).await;
    assert_eq!(refused.err().map(answers), Some(vec!["start refused\n".to_owned()]));
    Ok(())
}

#[rstest]
#[case::nothing(true, "", &[], Status::Running)]
#[case::nothing_of_a_stopped_machine(false, "", &[], Status::Running)]
#[case::the_edit(true, "edit", &["edit refused\n"], Status::Running)]
#[case::the_edit_of_a_stopped_machine(false, "edit", &["edit refused\n"], Status::Stopped)]
#[case::the_edit_and_the_start_after_it(true, "edit start", &["edit refused\n", "start refused\n"], Status::Stopped)]
#[case::the_stop_before_it(true, "stop", &["stop refused\n"], Status::Running)]
#[tokio::test]
async fn an_edit_leaves_a_machine_running_that_ran_when_lima_refuses(#[case] is_running: bool, #[case] refused: &str, #[case] want: &[&str], #[case] ended: Status) -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let willing = lima(home.path(), "")?;
    willing.apply("linux", &Configuration::default(), &Change::Create).await?;
    if !is_running {
        willing.stop("linux").await?;
    }
    let wanted = Configuration { cpus: NonZero::new(3), ..Configuration::default() };
    let change = wanted.change("linux", willing.instance("linux").await?.as_ref())?;
    let outcome = lima(home.path(), refused)?.apply("linux", &wanted, &change).await;
    let held = willing.instance("linux").await?.map(|held| held.status);
    assert_eq!((outcome.err().map(answers).unwrap_or_default(), held), (want.iter().map(|&answer| answer.to_owned()).collect(), Some(ended)));
    Ok(())
}

#[tokio::test]
async fn a_machine_whose_lima_is_gone_is_neither_absent_nor_known() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new()?;
    let lima = lima(home.path(), "")?;
    lima.apply("linux", &Configuration::default(), &Change::Create).await?;
    let gone = home.path().join("limactl");
    fs_err::remove_file(&gone)?;
    assert_eq!(lima.instance("other").await?, None);
    assert_matches!(lima.instance("linux").await, Err(LimaError::NotInstalled { instance, program }) if instance == "linux" && program == gone);
    Ok(())
}

#[test]
fn a_name_has_room_where_the_longest_socket_lima_opens_for_it_can_be_bound() -> Result<(), Box<dyn Error>> {
    let home = TempDir::new_in("/tmp")?;
    let lima = Lima::new("/opt/lima/bin/limactl".into(), home.path().to_owned(), OsStr::new("/bin"))?;
    for length in 1..=100 {
        let name = "m".repeat(length);
        let folder = home.path().join(&name);
        fs_err::create_dir(&folder)?;
        let bound = UnixListener::bind(folder.join("ssh.sock").with_added_extension("0".repeat(16)));
        assert_eq!(lima.require_socket_room(&name).is_ok(), bound.is_ok(), "a name of {length} characters: {bound:?}");
    }
    Ok(())
}
