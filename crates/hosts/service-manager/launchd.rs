use core::{iter, num::NonZero, ops::RangeInclusive, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use croner::time::days_in_month;
use itertools::{Itertools, iproduct};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::timeout;
use zirbana_machine::{MachineError, commands::shell, files::Entry};
use zirbana_terminal::process::{CommandError, ExitStatus, line};

use crate::errors::ServiceError;
use crate::manager::ServiceManager;
use crate::schedule::Recurrence;
use crate::service::{Activation, FileKind, Service, ServiceId, Trigger};
use crate::status::{ProcessState, ServiceStatus};
use crate::supervision::{Field, Reload, Restart, Scope, ServiceReload};
use crate::supervisor::{Control, Ending, Supervisor};

// --- [VALUES] --------------------------------------------------------------------------

const PERL: &str = "/usr/bin/perl";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Job {
    #[serde(default)]
    environment_variables: BTreeMap<String, String>,
    program: Option<String>,
    #[serde(default)]
    program_arguments: Vec<String>,
    #[serde(default)]
    run_at_load: bool,
    user_name: Option<String>,
    working_directory: Option<String>,
}

pub(crate) struct Domain<'manager> {
    manager: &'manager ServiceManager,
    scope: Scope,
    name: String,
    background: Option<String>,
}

impl<'manager> Domain<'manager> {
    pub(crate) async fn connect(manager: &'manager ServiceManager, scope: Scope) -> Result<Self, ServiceError> {
        let (name, background) = match scope {
            Scope::System => ("system".to_owned(), None),
            Scope::User => {
                let uid = manager.uid(None).await?;
                (format!("gui/{uid}"), Some(format!("user/{uid}")))
            }
        };
        Ok(Self { manager, scope, name, background })
    }

    async fn launchctl(&self, command: &[&str], job: Option<&str>, file: Option<&Path>) -> Result<Vec<u8>, MachineError> {
        let ask = async |domain: &str| {
            let target = iter::once(domain).chain(job).join("/");
            let words = iter::once("launchctl").chain(command.iter().copied()).chain([target.as_str()]).map(OsStr::new).chain(file.map(Path::as_os_str));
            self.manager.machine.with_privilege(self.scope.into()).exec(words).await
        };
        match (ask(&self.name).await, &self.background) {
            (Err(first), Some(background)) if is_absent(&first) => ask(background).await.map_err(|second| if is_absent(&second) { first } else { second }),
            (answer, _) => answer,
        }
    }

    async fn jobs(&self) -> Result<BTreeMap<String, ProcessState>, MachineError> {
        let table = self.manager.machine.with_privilege(self.scope.into()).text(["launchctl", "list"]).await?;
        let job = |line: &str| {
            let [pid, status, label] = line.split('\t').next_chunk().ok()?;
            let ended = || match status {
                "-" => Some(ExitStatus::Exited(0)),
                status => status.parse::<i32>().ok().map(|code| u32::try_from(code).map_or(ExitStatus::Signalled(code.saturating_neg()), ExitStatus::Exited)),
            };
            let process = pid.parse::<NonZero<u32>>().ok().map(|running| ProcessState::Running { pid: running }).or_else(|| ended().map(ProcessState::Ended));
            Some((label.to_owned(), process?))
        };
        table.lines().skip(1).map(|line| job(line).ok_or_else(|| self.manager.machine.malformed(format!("launchd job `{line}`"), None))).collect()
    }

    async fn disabled(&self) -> Result<BTreeSet<String>, MachineError> {
        let lines = String::from_utf8_lossy_owned(self.launchctl(&["print-disabled"], None, None).await?);
        Ok(lines.lines().filter_map(|line| line.trim().strip_prefix('"')?.strip_suffix("\" => disabled").map(str::to_owned)).collect())
    }

    async fn observed(&self) -> Result<(BTreeMap<String, ProcessState>, BTreeSet<String>), MachineError> {
        let (jobs, disabled) = tokio::join!(self.jobs(), self.disabled());
        Ok((jobs?, disabled?))
    }

    async fn installed(&self, name: &str) -> Result<(PathBuf, Job), ServiceError> {
        let id = ServiceId::new(name.to_owned(), self.scope);
        let paths = [Activation::Automatic, Activation::OnRequest].map(|start| self.manager.unit_path(&id, start));
        let lists = self.manager.machine.with_privilege(self.scope.into()).contents::<Vec<u8>>(paths.iter().map(PathBuf::as_path)).await?;
        let (path, bytes) = lists.into_iter().next().ok_or_else(|| io::Error::new(ErrorKind::NotFound, format!("{id} has no property list")))?;
        Ok((path, plist::from_bytes(&bytes).map_err(io::Error::other)?))
    }

    async fn unload(&self, name: &str) -> Result<bool, ServiceError> {
        match self.launchctl(&["bootout", "--wait"], Some(name), None).await {
            Err(error) if is_absent(&error) => Ok(false),
            unloaded => Ok(unloaded.map(|_| true)?),
        }
    }
}

#[async_trait]
impl Supervisor for Domain<'_> {
    async fn services(&self, prefix: &str) -> Result<BTreeMap<String, ServiceStatus>, ServiceError> {
        let needs_no_sudo = self.scope == Scope::User || self.manager.machine.is_local() && rustix::process::geteuid().is_root();
        let is_readable = needs_no_sudo || self.manager.read_units(self.scope, prefix).await?.keys().any(|path| FileKind::of(path) == Some(FileKind::Plist));
        if !is_readable {
            return Ok(BTreeMap::new());
        }
        let (jobs, disabled) = self.observed().await?;
        let status = |(name, process)| {
            let enabled = disabled.contains(&name).then_some(false);
            (name, ServiceStatus { process, enabled, ..ServiceStatus::default() })
        };
        Ok(jobs.into_iter().filter(|(name, _)| name.starts_with(prefix)).map(status).collect())
    }

    async fn observe(&self, name: &str) -> Result<ServiceStatus, ServiceError> {
        let (mut jobs, disabled) = self.observed().await?;
        Ok(ServiceStatus { process: jobs.remove(name).unwrap_or_default(), enabled: disabled.contains(name).then_some(false), ..ServiceStatus::default() })
    }

    async fn reload(&self, name: &str, reload: &ServiceReload, within: Duration) -> Result<(), ServiceError> {
        const RELOAD: &str = r#"
my $folder = shift;
local $/ = "\0";
%ENV = ((map { exists $ENV{$_} ? ($_, $ENV{$_}) : () } qw(HOME LOGNAME SHELL TMPDIR USER)), map { chomp; split /=/, $_, 2 } <STDIN>);
open STDIN, '<', '/dev/null' or die $!;
chdir $folder or die "$folder: $!\n";
exec { $ARGV[0] } @ARGV or die "$ARGV[0]: $!\n";
"#;
        let words = match reload {
            ServiceReload::Program(Reload::Signal(signal)) => return self.control(name, Control::Signal(*signal)).await,
            ServiceReload::Program(Reload::Command(words)) => words,
            ServiceReload::Notify => return Err(self.manager.unsupported(name, Field::NotifyReload, "notify".to_owned())),
        };
        let (_, Job { environment_variables, user_name, working_directory, .. }) = self.installed(name).await?;
        let process = self.observe(name).await?.process;
        let ProcessState::Running { pid } = process else { return Err(ServiceError::ReloadEnded { service: name.to_owned(), process }) };
        let login = user_name.as_deref().into_iter().flat_map(|user| ["sudo", "-n", "-H", "-u", user, "--"]);
        let command = login.chain([PERL, "-e", RELOAD, working_directory.as_deref().unwrap_or("/")]).chain(words.iter().map(String::as_str));
        let variables = environment_variables.iter().map(|(variable, value)| format!("{variable}={value}\0")).chain([format!("MAINPID={pid}\0")]).collect::<String>();
        let (machine, operation) = (self.manager.machine.with_privilege(self.scope.into()), format!("reload of `{name}`"));
        let reloading = timeout(within, async { machine.open(command).await?.success(variables.as_bytes()).await });
        match reloading.await.map_err(|_| MachineError::Timeout { host: machine.host().into_owned(), operation })? {
            Err(MachineError::Command { host, source }) => Err(MachineError::Command { host, source: CommandError { command: line(words.iter()), ..source } }.into()),
            answer => Ok(answer.map(drop)?),
        }
    }

    async fn relaunch(&self, name: &str) -> Result<(), ServiceError> {
        const LOG: &str = r#"mkdir -p -- "$1" && { test -z "$3" || { : >> "$2" && chown -- "$3" "$2"; }; }"#;
        if self.disabled().await?.contains(name) {
            self.control(name, Control::Enable).await?;
        }
        let (path, Job { user_name, .. }) = self.installed(name).await?;
        let log = self.manager.log_path(&ServiceId::new(name.to_owned(), self.scope));
        let words = [self.manager.folders(self.scope).logs.as_os_str(), log.as_os_str(), OsStr::new(user_name.as_deref().unwrap_or_default())];
        self.manager.machine.with_privilege(self.scope.into()).exec(shell(LOG).args(words)).await?;
        self.unload(name).await?;
        Ok(self.launchctl(&["bootstrap"], None, Some(&path)).await.map(drop)?)
    }

    async fn end(&self, name: &str, _: Ending) -> Result<ServiceStatus, ServiceError> {
        let status = self.observe(name).await?;
        self.unload(name).await?;
        Ok(ServiceStatus { process: Some(status.process).filter(|process| matches!(process, ProcessState::Ended(_))).unwrap_or_default(), ..status })
    }

    async fn control(&self, name: &str, action: Control) -> Result<(), ServiceError> {
        let command: &[&str] = match action {
            Control::Resume =>
                return match self.observe(name).await? {
                    ServiceStatus { process: ProcessState::NotLoaded, .. } => self.relaunch(name).await,
                    ServiceStatus { enabled: Some(false), .. } => self.control(name, Control::Enable).await,
                    ServiceStatus { .. } => Ok(()),
                },
            Control::Stop if self.unload(name).await? => return Ok(()),
            Control::Stop => return self.installed(name).await.map(drop),
            Control::Start => &["kickstart"],
            Control::TryRestart if self.observe(name).await?.process.pid().is_none() => return Ok(()),
            Control::Restart | Control::TryRestart => &["kickstart", "-k"],
            Control::Enable | Control::Disable => {
                self.installed(name).await?;
                if action == Control::Enable { &["enable"] } else { &["disable"] }
            }
            Control::Freeze => &["kill", "SIGSTOP"],
            Control::Thaw => &["kill", "SIGCONT"],
            Control::Signal(signal) => &["kill", &format!("SIG{signal}")],
        };
        match self.launchctl(command, Some(name), None).await {
            Err(error) if is_absent(&error) && matches!(action, Control::Start | Control::Restart) => {
                self.control(name, Control::Resume).await?;
                match self.installed(name).await? {
                    (_, Job { run_at_load: true, .. }) => Ok(()),
                    (_, Job { run_at_load: false, .. }) => Ok(self.launchctl(command, Some(name), None).await.map(drop)?),
                }
            }
            answer => Ok(answer.map(drop)?),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_absent(error: &MachineError) -> bool {
    const NO_PROCESS_DOMAIN_OR_SERVICE: [ExitStatus; 3] = [ExitStatus::Exited(3), ExitStatus::Exited(112), ExitStatus::Exited(113)];
    matches!(error, MachineError::Command { source, .. } if NO_PROCESS_DOMAIN_OR_SERVICE.contains(&source.status))
}

// --- [PROPERTY_LISTS]

pub(crate) fn render_job(manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
    const ENTRIES: usize = 1_000;
    const LIMIT: &str = "
use Time::HiRes qw(alarm);
my $limit = shift;
my $child = fork // die $!;
$child or exec { $ARGV[0] } @ARGV or die $!;
$SIG{$_} = sub { kill shift, $child } for qw(HUP INT QUIT TERM USR1 USR2 WINCH);
$SIG{ALRM} = sub {
    kill 'KILL', $child;
    waitpid $child, 0;
    $SIG{ALRM} = 'DEFAULT';
    kill 'ALRM', $$;
};
alarm $limit;
waitpid $child, 0;
my $status = $?;
alarm 0;
my $signal = $status & 127;
$SIG{$_} = 'DEFAULT' for keys %SIG;
kill $signal, $$ if $signal;
exit ($status >> 8);
";
    const DATED: &str = r"
my ($declared, $moved, $job) = (splice(@ARGV, 0, 2), $ENV{XPC_SERVICE_NAME});
unless (`{ /bin/launchctl blame system/$job || /bin/launchctl blame gui/$</$job || /bin/launchctl blame user/$</$job; } 2>/dev/null` =~ /^(?!xpc event)\S/) {
    my ($slept, $woke) = `/usr/sbin/sysctl kern.sleeptime kern.waketime` =~ /\bsec = (\d+)/g;
    for (my $at = int(time / 60) * 60; ; $at -= 60) {
        my ($minute, $hour, $day, $month, $weekday) = (localtime $at)[1 .. 4, 6];
        $_ = join ' ', $month + 1, $day, $weekday, $hour, $minute;
        last if /^(?:$declared)$/;
        exit if $at < $slept || $at >= $woke && /^(?:$moved)$/;
    }
}
";
    let Service { id, user, limits, logs, start, trigger, background, stop, .. } = service;
    let (schedule, unsupported) = (trigger.schedule(), |field, value| manager.unsupported(&id.name, field, value));
    let (command, folder) = manager.execution(service)?;
    let intervals = schedule.map(|schedule| schedule.timing.entries(&id.name, calendar_intervals)).transpose().map_err(|rules| unsupported(Field::Schedule, rules))?;
    let entries = intervals.as_ref().map_or(0, BTreeSet::len);
    (entries <= ENTRIES).ok_or_else(|| unsupported(Field::Schedule, format!("{entries} calendar entries, more than {ENTRIES}")))?;
    let rollovers = intervals.iter().flatten().filter_map(|interval| match *interval {
        [Some(2), Some(29), weekday, hour, minute] => Some([Some(4), Some(1), weekday, hour, minute]),
        _ => None,
    });
    let expression = |dates: BTreeSet<[Option<u16>; 5]>| dates.into_iter().map(|date| date.map(|unit| unit.map_or_else(|| r"\d+".to_owned(), |value| value.to_string())).join(" ")).join("|");
    let [declared, moved] = [intervals.clone().unwrap_or_default(), rollovers.collect()].map(expression);
    let limit = iter::chain(schedule.map(|schedule| schedule.within), service.runtime_limit).min();
    let limit = limit.map(|within| within.max(Duration::from_micros(1)).as_secs_f64().to_string());
    let limited = limit.as_deref().map(|seconds| match moved.as_str() {
        "" => vec![PERL, "-e", LIMIT, seconds],
        moved => vec![PERL, "-e", DATED, "-e", LIMIT, &declared, moved, seconds],
    });
    let words = limited.into_iter().flatten().chain(command.iter().map(String::as_str)).collect::<Vec<_>>();
    let unreadable = words.iter().copied().chain(folder.as_deref()).chain(user.as_deref()).find(|text| text.contains('\0'));
    unreadable.map_or(Ok(()), |text| Err(unsupported(Field::Text, text.to_owned())))?;
    let log = manager.text(&id.name, &manager.log_path(id))?;
    let files = limits.files.map(|files| json!({ "NumberOfFiles": files }));
    let units = |interval: [Option<u16>; 5]| iter::zip(["Month", "Day", "Weekday", "Hour", "Minute"], interval).filter_map(|(unit, value)| Some((unit, value?))).collect::<BTreeMap<_, _>>();
    let keys = json!({
        "EnvironmentVariables": manager.variables(service),
        "ExitTimeOut": stop.within.as_secs().saturating_add(u64::from(stop.within.subsec_nanos() > 0)).max(1),
        "HardResourceLimits": files,
        "KeepAlive": match trigger {
            Trigger::Continuous { restart: Restart::Always, .. } => Some(json!(true)),
            Trigger::Continuous { restart: Restart::OnFailure, .. } => Some(json!({ "SuccessfulExit": false })),
            Trigger::Schedule { retries: true, .. } => Some(json!({ "SuccessfulExit": false, "AfterInitialDemand": true })),
            Trigger::Continuous { restart: Restart::Never, .. } | Trigger::Schedule { retries: false, .. } => None,
        },
        "Label": id.name,
        "LimitLoadToSessionType": match id.scope {
            Scope::User => vec!["Aqua", "Background"],
            Scope::System => vec!["System"],
        },
        "LowPriorityIO": background.then_some(true),
        "Nice": background.then_some(1),
        "ProgramArguments": words,
        "RunAtLoad": *background || schedule.is_none(),
        "SoftResourceLimits": files,
        "StandardErrorPath": log,
        "StandardOutPath": log,
        "StartCalendarInterval": intervals.map(|intervals| intervals.into_iter().map(units).collect::<Vec<_>>()),
        "UserName": user,
        "WorkingDirectory": folder,
    });
    let mut list = Vec::new();
    plist::to_writer_xml(&mut list, &keys.as_object().into_iter().flatten().filter(|(_, value)| !value.is_null()).collect::<BTreeMap<_, _>>()).map_err(io::Error::other)?;
    let rotation = logs.as_ref().map(serde_json::to_vec).transpose().map_err(io::Error::from)?;
    Ok(iter::once((manager.unit_path(id, *start), Entry::File(list))).chain(rotation.map(|limits| (manager.state_path(id, "logs"), Entry::File(limits)))).collect())
}

fn calendar_intervals(Recurrence { years, months, days, from_end, weekdays, hours, minutes, seconds }: Recurrence) -> Option<Vec<[Option<u16>; 5]>> {
    let each = |values: Vec<u16>, every: RangeInclusive<u16>| if values.is_empty() { every.collect() } else { values };
    let dates = match (weekdays.as_slice(), months.as_slice(), days.as_slice()) {
        ([], [], []) => vec![[None; 3]],
        (weekdays, [], []) => weekdays.iter().map(|&weekday| [None, None, Some(weekday)]).collect(),
        ([], [], days) if days.iter().all(|&day| day <= 28) => days.iter().map(|&day| [None, Some(day), None]).collect(),
        ([], ..) => {
            let dates = iproduct!(each(months, 1..=12), each(days, 1..=31)).filter(|&(month, day)| u32::from(day) <= days_in_month(2_024, month.into()));
            dates.map(|(month, day)| [Some(month), Some(day), None]).collect()
        }
        _ => return None,
    };
    let hours = match hours.as_slice() {
        [] if dates.iter().all(|[_, day, _]| day.is_none()) => vec![None],
        _ => each(hours, 0..=23).into_iter().map(Some).collect(),
    };
    let intervals = iproduct!(dates, hours, each(minutes, 0..=59)).map(|([month, day, weekday], hour, minute)| [month, day, weekday, hour, Some(minute)]);
    (years.is_empty() && !from_end && seconds == [0]).then(|| intervals.collect())
}

// --- [DECODING]

pub(crate) fn decode(list: &[u8]) -> io::Result<(BTreeMap<String, String>, BTreeMap<String, Value>)> {
    let invalid = |source| io::Error::new(ErrorKind::InvalidData, source);
    let Job { environment_variables, .. } = plist::from_bytes(list).map_err(invalid)?;
    let keys = plist::from_bytes::<BTreeMap<String, Value>>(list).map_err(invalid)?;
    Ok((environment_variables, keys.into_iter().filter(|(key, _)| key != "EnvironmentVariables").collect()))
}

pub(crate) fn command_words(bytes: &[u8]) -> Option<BTreeSet<String>> {
    let Job { program, program_arguments, .. } = plist::from_bytes(bytes).ok()?;
    Some(iter::chain(program, program_arguments).collect())
}
