use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::process::{Command, Stdio};

use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use sysexits::ExitCode;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::time::timeout;

use super::{DEADLINE, Group, Process, Project};

const DEFINITION: &str = r#"export default {
    schema: "<version>", backend: "tools",
    apps: [
        { id: "app:web", source: { node: { path: "./web" } },
          settings: { logLevel: "info", stripeKey: {"secret":{}} } },
        { id: "app:worker", source: { node: { path: "./worker" } } }
    ]
};"#;

const INPUT: &str = "ZIRBANA_APP_WEB__STRIPE_KEY";

fn exec(root: &Project, app: &str, command: &[&OsStr], secret: Option<&OsStr>) -> Command {
    let mut command_line = root.command();
    command_line
        .args(["exec", &format!("app:{app}"), "--"])
        .args(command)
        .env("ZIRBANA_APP_WORKER__STRIPE_KEY", "unrelated")
        .env_remove(INPUT)
        .env_remove("OTEL_SERVICE_NAME")
        .env("OTEL_EXPORTER_OTLP_ENDPOINT", "http://host-collector.example:4318")
        .env("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc")
        .env_remove("OTEL_NODE_RESOURCE_DETECTORS")
        .envs(secret.map(|value| (INPUT, value)));
    command_line
}

fn shell(root: &Project, script: &str) -> Command { exec(root, "web", &["/bin/sh", "-c", script].map(OsStr::new), Some(OsStr::new("web-value"))) }

// --- [STATUS] --------------------------------------------------------------------------

#[rstest]
#[case::successful("exit 0", 0)]
#[case::nonzero("exit 7", 7)]
#[case::signal("kill -TERM $$", 128 + Signal::TERM.as_raw())]
fn exec_returns_the_childs_exit_status(#[case] end: &str, #[case] status: i32) -> io::Result<()> {
    let root = Project::new(DEFINITION)?;
    let output = Process::captured(&mut shell(&root, &format!("printf 'ran\\n'; {end}")))?;
    assert_eq!((output.status.code(), output.stdout.as_slice(), output.stderr.as_slice()), (Some(status), b"ran\n".as_slice(), b"".as_slice()), "{end}");
    Ok(())
}

#[test]
fn exec_reports_a_missing_executable_in_the_childs_launch_error() -> io::Result<()> {
    let root = Project::new(DEFINITION)?;
    let missing = root.path().join("absent-program");
    let output = Process::captured(&mut exec(&root, "web", &[missing.as_os_str()], Some(OsStr::new("web-value"))))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::DataErr), b"".as_slice()), "{stderr}");
    assert!(stderr.contains("run the command") && stderr.contains("No such file or directory"), "{stderr}");
    Ok(())
}

#[tokio::test]
async fn exec_forwards_an_interrupt_sent_only_to_the_controller() -> io::Result<()> {
    let root = Project::new(DEFINITION)?;
    let mut command = tokio::process::Command::from(shell(&root, "trap 'printf \"interrupted\\n\"; exit 9' INT; printf 'ready\\n'; while :; do sleep 1; done"));
    let mut child = command.process_group(0).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
    let pid = child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or(ErrorKind::NotFound)?;
    let _group = Group(pid);
    let stdout = child.stdout.take().ok_or(ErrorKind::NotFound)?;
    let mut lines = BufReader::new(stdout).lines();
    assert_eq!(timeout(DEADLINE, lines.next_line()).await??.as_deref(), Some("ready"), "the child installed the interrupt handler");
    kill_process(pid, Signal::INT)?;
    let handled = timeout(DEADLINE, lines.next_line()).await??;
    let ended = timeout(DEADLINE, child.wait()).await??;
    assert_eq!((handled.as_deref(), ended.code()), (Some("interrupted"), Some(9)), "only the controller received the initiating signal");
    Ok(())
}

// --- [OUTPUT] --------------------------------------------------------------------------

#[test]
fn exec_preserves_terminal_bytes_and_the_controllers_process_group() -> io::Result<()> {
    let root = Project::new(DEFINITION)?;
    let script = "test -t 1 && test -t 2 || exit 15; printf 'stdout\\377\\n'; printf 'stderr\\001\\n' >&2; ps -o pgid= -p $$; ps -o pgid= -p \"$PPID\"";
    let mut controller = Process::start(&mut shell(&root, script), Some(tempfile::tempfile()?))?;
    let group = controller.child.id();
    let output = controller.output()?;
    let (stdout, groups) = output.stdout.split_at(output.stdout.iter().position(|&byte| byte == b'\n').ok_or(ErrorKind::InvalidData)? + 1);
    let groups = str::from_utf8(groups).map_err(io::Error::other)?.split_ascii_whitespace().map(str::parse::<u32>).collect::<Result<Vec<_>, _>>().map_err(io::Error::other)?;
    assert_eq!(
        (output.status.code(), stdout, output.stderr.as_slice(), groups.as_slice()),
        (Some(0), b"stdout\xff\n".as_slice(), b"stderr\x01\n".as_slice(), &[group, group][..]),
        "each stream retains its bytes and both programs belong to the group started by the test"
    );
    Ok(())
}

#[test]
fn exec_drains_foreground_output_before_a_descendant_closes_its_terminal() -> io::Result<()> {
    let root = Project::new(DEFINITION)?;
    let script = concat!(
        "mkfifo ready release || exit 16; yes stdout | head -n 140003; yes stderr | head -n 110007 >&2; ",
        "(printf 'background\\n'; printf 'ready\\n' > ready; read -r done < release) & ",
        "read -r started < ready; exit 5"
    );
    let output = Process::captured(&mut shell(&root, script))?;
    assert_eq!(output.status.code(), Some(5), "the foreground exit reaches the caller");
    let mut expected = b"stdout\n".repeat(140_003);
    expected.extend_from_slice(b"background\n");
    assert!(
        output.stdout == expected && output.stderr == b"stderr\n".repeat(110_007),
        "the two exact streams survive the foreground exit, received {} stdout / {} stderr bytes",
        output.stdout.len(),
        output.stderr.len()
    );
    Ok(())
}

#[test]
fn exec_keeps_the_childs_status_when_the_caller_closes_its_reader() -> io::Result<()> {
    let root = Project::new(DEFINITION)?;
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let output = Process::start(shell(&root, "yes line | head -n 100000; printf 'drained\\n' >&2; exit 3").stdout(writer), None)?.output()?;
    assert_eq!((output.status.code(), output.stderr.as_slice()), (Some(3), b"drained\n".as_slice()), "stdout closed and the child still wrote to stderr");
    Ok(())
}

#[test]
fn exec_keeps_the_childs_status_and_reports_a_non_pipe_write_failure() -> io::Result<()> {
    let root = Project::new(DEFINITION)?;
    let zirbana = shell(&root, "yes line | head -n 300000; printf 'drained\\n' >&2; exit 3");
    let mut capped = Command::new("/bin/sh");
    capped.current_dir(root.path()).stdin(Stdio::null());
    capped.args(["-c", r#"trap '' XFSZ; ulimit -f 64; exec "$0" "$@""#]).arg(zirbana.get_program()).args(zirbana.get_args());
    zirbana.get_envs().for_each(|(name, value)| match value {
        Some(value) => {
            capped.env(name, value);
        }
        None => {
            capped.env_remove(name);
        }
    });
    let file = tempfile::tempfile()?;
    let output = Process::start(capped.stdout(file.try_clone()?), None)?.output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stderr}");
    let retained = file.metadata()?.len();
    assert!(retained > 0 && retained < 300_000 * 5, "the process crossed the shell's file size limit at {retained} bytes");
    assert!(stderr.contains("drained\n") && stderr.contains("could not drain pseudoterminal output") && stderr.contains("File too large"), "{stderr}");
    Ok(())
}

// --- [SETTINGS] ------------------------------------------------------------------------

#[test]
fn exec_binds_only_the_selected_apps_settings_and_keeps_bytes() -> io::Result<()> {
    let value = b"value-\xff-raw".as_slice();
    let root = Project::new(DEFINITION)?;
    let script = concat!(
        "printf '%s\\n' \"$ZIRBANA_LOG_LEVEL\" \"$ZIRBANA_STRIPE_KEY\" \"$OTEL_SERVICE_NAME\" ",
        "\"$OTEL_EXPORTER_OTLP_PROTOCOL\" \"$OTEL_NODE_RESOURCE_DETECTORS\" \"${OTEL_EXPORTER_OTLP_ENDPOINT-unset}\" ",
        "\"${ZIRBANA_APP_WEB__STRIPE_KEY-unset}\" \"${ZIRBANA_APP_WORKER__STRIPE_KEY-unset}\""
    );
    let output = Process::captured(&mut exec(&root, "web", &["/bin/sh", "-c", script].map(OsStr::new), Some(OsStr::from_bytes(value))))?;
    let expected = [b"info\n".as_slice(), value, b"\nweb\nhttp/protobuf\nenv,host,os,process\nunset\nunset\nunset\n"].concat();
    assert_eq!((output.status.code(), output.stdout, output.stderr), (Some(0), expected, Vec::new()), "setting, raw value, telemetry, and absence of input variables");
    Ok(())
}

#[rstest]
#[case::missing_value("web", None, ExitCode::DataErr, &["ZIRBANA_APP_WEB__STRIPE_KEY"])]
#[case::missing_app("ghost", Some(OsStr::new("web-value")), ExitCode::DataErr, &["ghost", "web", "worker"])]
fn exec_reports_the_refusal_before_launching_the_child(#[case] app: &str, #[case] value: Option<&OsStr>, #[case] status: ExitCode, #[case] named: &[&str]) -> io::Result<()> {
    let root = Project::new(DEFINITION)?;
    let output = Process::captured(&mut exec(&root, app, &["/bin/sh", "-c", "printf 'ran\\n' > ran"].map(OsStr::new), value))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        (ExitCode::try_from(output.status), output.stdout.as_slice(), fs_err::exists(root.path().join("ran"))?, named.iter().all(|name| stderr.contains(&format!("`{name}`")))),
        (Ok(status), b"".as_slice(), false, true),
        "{app}: {stderr}"
    );
    Ok(())
}
