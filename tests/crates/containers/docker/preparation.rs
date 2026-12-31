use core::fmt::Display;
use core::iter;
use std::env;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::os::unix::process::{CommandExt, parent_id};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use crate::reaper::{Object, Reaper};

// --- [TYPES] ---------------------------------------------------------------------------

struct Run {
    folder: PathBuf,
    objects: String,
}

impl Run {
    fn current() -> io::Result<&'static Self> {
        static CURRENT: OnceLock<Run> = OnceLock::new();
        CURRENT.get_or_try_init(|| {
            let objects = format!("zirbana-tests.{}", run_id()?);
            let run = Self { folder: format!("/tmp/{objects}").into(), objects };
            match fs_err::create_dir(&run.folder) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
                created => created.and_then(|()| run.reap()),
            }?;
            Ok(run)
        })
    }

    fn reap(&self) -> io::Result<()> {
        const AFTER_THE_RUN: &str = r#"
            objects=$1 run=$2
            shift 2
            {
                echo "$objects"
                tail --pid="$run" -f /dev/null
                for preparation in "$0"/*.lock; do flock "$preparation" true; done
                rm -r "$0"
            } | for pause in 0 1 2 4 8; do sleep "$pause"; "$@" && break; done &"#;
        let (reaper, objects) = (Reaper::command(None)?, Object::Named(&format!("{}.*", self.objects)).to_string());
        let program = iter::once(reaper.get_program()).chain(reaper.get_args());
        detached(AFTER_THE_RUN).arg(&self.folder).args([objects, parent_id().to_string()]).args(program).stdin(Stdio::null()).status().map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn run_id() -> io::Result<String> {
    env::var("NEXTEST_RUN_ID").map_err(|_| io::Error::other("NEXTEST_RUN_ID is not set. Run this case through `cargo nextest run --profile host`, whose cases share what they need"))
}

pub fn prepare(name: impl Display, script: &str, arguments: impl IntoIterator<Item: AsRef<OsStr>>) -> io::Result<String> {
    const RECORD: &str = r#"
        began=$(date +%s)
        bash -euo pipefail -c "$@" </dev/null >"$0.answer" 2>"$0.report"
        status=$?
        echo "$2 took $(($(date +%s) - began)) s and ended with $status" | tee -a "$0.report" >>/tmp/zirbana-tests.times
        echo $status >"$0.status""#;
    let run = Run::current()?;
    let read = |kind: &str| fs_err::read_to_string(run.folder.join(format!("{name}.{kind}"))).map(|text| text.trim_end().to_owned());
    let lock = fs_err::File::create(run.folder.join(format!("{name}.lock")))?;
    lock.lock()?;
    let status = read("status").or_else(|_| {
        let mut preparation = detached(RECORD);
        preparation.arg(run.folder.join(name.to_string())).args([script, &format!("{}.{name}", run.objects)]).args(arguments).stdin(lock.into_file());
        preparation.status().and_then(|_| read("status"))
    })?;
    (status == "0").ok_or_else(|| io::Error::other(format!("{name} could not be prepared: {}", read("report").unwrap_or_else(|error| error.to_string()))))?;
    read("answer")
}

fn detached(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", script]).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
    command
}
