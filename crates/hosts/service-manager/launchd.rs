use core::{iter, num::NonZero, ops::RangeInclusive, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use croner::time::days_in_month;
use futures::future::OptionFuture;
use itertools::{Itertools, iproduct};
use plist::{Dictionary, Value};
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::{Machine, MachineError, files::Entry};
use zirbana_terminal::process::ExitStatus;

use crate::errors::ServiceError;
use crate::manager::{Control, ServiceManager, Supervisor};
use crate::plan::Difference;
use crate::schedule::{Recurrence, Schedule, Timing};
use crate::service::{Service, ServiceId};
use crate::status::{ProcessState, ServiceStatus};
use crate::supervision::{Field, Restart, Scope, Start};

// --- [TYPES] ---------------------------------------------------------------------------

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
                let printed = manager.machine.exec(["id", "-u"], &[], Privilege::User).await?;
                let uid = String::from_utf8_lossy(&printed);
                (format!("gui/{}", uid.trim()), Some(format!("user/{}", uid.trim())))
            }
        };
        Ok(Self { manager, scope, name, background })
    }

    async fn launchctl(&self, command: &[&str], target_suffix: &str, plist: Option<&Path>) -> Result<Vec<u8>, MachineError> {
        let ask = async |domain: &str| {
            let target = format!("{domain}{target_suffix}");
            let words = iter::once("launchctl").chain(command.iter().copied()).chain([target.as_str()]).map(OsStr::new).chain(plist.map(Path::as_os_str));
            self.manager.machine.exec(words, &[], self.scope.into()).await
        };
        match (ask(&self.name).await, &self.background) {
            (Err(first), Some(background)) if is_absent(&first) => ask(background).await.map_err(|second| if is_absent(&second) { first } else { second }),
            (settled, _) => settled,
        }
    }

    async fn jobs(&self) -> Result<BTreeMap<String, ProcessState>, MachineError> {
        let printed = self.manager.machine.exec(["launchctl", "list"], &[], self.scope.into()).await?;
        let listed = String::from_utf8_lossy(&printed);
        let job = |line: &str| {
            let [pid, status, label] = line.split('\t').next_chunk().ok()?;
            let ended = || match status {
                "-" => Some(ExitStatus::Exited(0)),
                status => status.parse::<i32>().ok().map(|code| u32::try_from(code).map_or(ExitStatus::Signalled(code.saturating_neg()), ExitStatus::Exited)),
            };
            let process = pid.parse::<NonZero<u32>>().ok().map(|running| ProcessState::Running { pid: running }).or_else(|| ended().map(ProcessState::Ended));
            Some((label.to_owned(), process?))
        };
        listed.lines().skip(1).map(|line| job(line).ok_or_else(|| self.manager.machine.malformed(format!("launchd job `{line}`"), None))).collect()
    }

    async fn disabled(&self) -> Result<BTreeSet<String>, MachineError> {
        let lines = String::from_utf8_lossy_owned(self.launchctl(&["print-disabled"], "", None).await?);
        Ok(lines.lines().filter_map(|line| line.trim().strip_prefix('"')?.strip_suffix("\" => disabled").map(str::to_owned)).collect())
    }

    async fn observed(&self) -> Result<(BTreeMap<String, ProcessState>, BTreeSet<String>), MachineError> {
        let (jobs, disabled) = tokio::join!(self.jobs(), self.disabled());
        Ok((jobs?, disabled?))
    }

    async fn property_list(&self, id: &ServiceId) -> Result<(PathBuf, Dictionary), ServiceError> {
        let paths = [Start::Login, Start::Manual].map(|start| self.manager.unit_path(id, start));
        let held = self.manager.machine.read_all(paths.iter().map(PathBuf::as_path), self.scope.into()).await?;
        let (path, bytes) = held.into_iter().next().ok_or_else(|| io::Error::new(ErrorKind::NotFound, format!("{id} has no property list")))?;
        Ok((path, plist::from_bytes(&bytes).map_err(io::Error::other)?))
    }

    async fn unload(&self, name: &str) -> Result<(), ServiceError> {
        match self.launchctl(&["bootout", "--wait"], &format!("/{name}"), None).await {
            Err(error) if !is_absent(&error) => Err(error.into()),
            Ok(_) | Err(_) => Ok(()),
        }
    }
}

#[async_trait]
impl Supervisor for Domain<'_> {
    async fn services(&self, prefix: &str, installed: BTreeSet<String>) -> Result<BTreeMap<String, ServiceStatus>, ServiceError> {
        let is_listable = self.scope == Scope::User || !installed.is_empty() || (matches!(self.manager.machine, Machine::Local) && rustix::process::geteuid().is_root());
        let observing = OptionFuture::from(is_listable.then(|| self.observed()));
        let (jobs, disabled) = observing.await.transpose()?.unwrap_or_default();
        let status = |(name, process)| {
            let enabled = disabled.contains(&name).then_some(false);
            (name, ServiceStatus { process, enabled, ..ServiceStatus::default() })
        };
        Ok(jobs.into_iter().filter(|(name, _)| name.starts_with(prefix)).map(status).collect())
    }

    async fn status(&self, name: &str) -> Result<ServiceStatus, ServiceError> {
        let (mut jobs, disabled) = self.observed().await?;
        Ok(ServiceStatus { process: jobs.remove(name).unwrap_or_default(), enabled: disabled.contains(name).then_some(false), ..ServiceStatus::default() })
    }

    async fn start(&self, name: &str, restart: bool) -> Result<(), ServiceError> {
        const LOG: &str = r#"mkdir -p -- "$1" && { test -z "$3" || { : >> "$2" && chown -- "$3" "$2"; }; }"#;
        let ServiceStatus { process, enabled, .. } = self.status(name).await?;
        let place = format!("/{name}");
        OptionFuture::from((enabled == Some(false)).then(|| self.launchctl(&["enable"], &place, None))).await.transpose()?;
        let is_loaded = process != ProcessState::NotLoaded;
        let loading = (restart || !is_loaded).then(async || {
            let id = ServiceId::new(name.to_owned(), self.scope);
            let (path, list) = self.property_list(&id).await?;
            let user = list.get("UserName").and_then(Value::as_string).unwrap_or_default();
            let words = [self.manager.folders(self.scope).logs.as_os_str(), self.manager.log_path(&id).as_os_str(), OsStr::new(user)].map(OsStr::to_owned);
            self.manager.machine.exec(shell(LOG, words), &[], self.scope.into()).await?;
            OptionFuture::from(is_loaded.then(|| self.unload(name))).await.transpose()?;
            self.launchctl(&["bootstrap"], "", Some(&path)).await.map_err(ServiceError::from)
        });
        OptionFuture::from(loading).await.transpose().map(drop)
    }

    async fn stop(&self, name: &str, _: bool) -> Result<(), ServiceError> { self.unload(name).await }

    async fn control(&self, name: &str, action: Control) -> Result<(), ServiceError> {
        let command: &[&str] = match action {
            Control::Stop => return self.unload(name).await,
            Control::Start => &["kickstart"],
            Control::Restart => &["kickstart", "-k"],
            Control::Enable => &["enable"],
            Control::Disable => &["disable"],
            Control::Signal(signal) => &["kill", &format!("SIG{signal}")],
        };
        let place = format!("/{name}");
        match self.launchctl(command, &place, None).await {
            Err(error) if is_absent(&error) && matches!(action, Control::Start | Control::Restart) => {
                self.start(name, false).await?;
                let (_, list) = self.property_list(&ServiceId::new(name.to_owned(), self.scope)).await?;
                let is_waiting = list.get("RunAtLoad").and_then(Value::as_boolean) != Some(true);
                Ok(OptionFuture::from(is_waiting.then(|| self.launchctl(command, &place, None))).await.transpose().map(drop)?)
            }
            settled => Ok(settled.map(drop)?),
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
    const LIMITED: &str = "alarm shift; exec { $ARGV[0] } @ARGV or die $!";
    const COMMAND: &str = "
use Time::HiRes qw(alarm);
my $limit = shift;
my $child = fork // die $!;
$child or exec { $ARGV[0] } @ARGV or die $!;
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
$SIG{ALRM} = 'DEFAULT';
kill $signal, $$ if $signal;
exit ($status >> 8);
";
    const DATED: &str = r"
my ($stated, $moved, $job) = (splice(@ARGV, 0, 2), $ENV{XPC_SERVICE_NAME});
unless (`{ /bin/launchctl blame system/$job || /bin/launchctl blame gui/$</$job || /bin/launchctl blame user/$</$job; } 2>/dev/null` =~ /^(?!xpc event)\S/) {
    my ($slept, $woke) = `/usr/sbin/sysctl kern.sleeptime kern.waketime` =~ /\bsec = (\d+)/g;
    for (my $at = int(time / 60) * 60; ; $at -= 60) {
        my ($minute, $hour, $day, $month, $weekday) = (localtime $at)[1 .. 4, 6];
        $_ = join ' ', $month + 1, $day, $weekday, $hour, $minute;
        last if /^(?:$stated)$/;
        exit if $at < $slept || $at >= $woke && /^(?:$moved)$/;
    }
}
";
    let Service { id, arguments, user, limits, logs, start, schedule, background, restart, stop, .. } = service;
    let unsupported = |field, found| manager.unsupported(&id.name, field, found);
    service.environment_file.as_ref().map_or(Ok(()), |path| Err(unsupported(Field::Environment, path.display().to_string())))?;
    let (program, folder) = manager.execution(service)?;
    let (timing, dates) = match schedule {
        None => (None, None),
        Some(Schedule { timing: Timing::Calendar { zone: Some(zone), .. }, .. }) => return Err(unsupported(Field::TimeZone, format!("{zone:?}"))),
        Some(Schedule { timing, .. }) => match timing.calendar_entries(manager, &id.name, calendar_intervals)? {
            stated if stated.len() > ENTRIES => return Err(unsupported(Field::Schedule, format!("{} calendar entries, more than {ENTRIES}", stated.len()))),
            stated => {
                let leap = stated.iter().filter(|row| (row.get("Month"), row.get("Day")) == (Some(&2), Some(&29)));
                let moved = leap.map(|row| iter::chain(row.clone(), [("Month", 4), ("Day", 1)]).collect::<BTreeMap<_, _>>()).collect::<BTreeSet<_>>();
                let expression = |rows: &BTreeSet<BTreeMap<&str, u16>>| {
                    rows.iter().map(|row| ["Month", "Day", "Weekday", "Hour", "Minute"].map(|unit| row.get(unit).map_or_else(|| r"\d+".to_owned(), u16::to_string)).join(" ")).join("|")
                };
                let dates = (!moved.is_empty()).then(|| [&stated, &moved].map(expression));
                (Some(stated.into_iter().map(|row| Dictionary::from_iter(row).into()).collect::<Vec<Value>>().into()), dates)
            }
        },
    };
    let sessions: &[&str] = match id.scope {
        Scope::User => &["Aqua", "Background"],
        Scope::System => &["System"],
    };
    let listed = |words: &[&str]| Value::from(words.iter().map(|&word| Value::from(word)).collect::<Vec<_>>());
    let whole = |within: Duration| within.as_secs().saturating_add(u64::from(within.subsec_nanos() > 0)).max(1);
    let within = schedule.as_ref().map(|schedule| schedule.within).into_iter().chain(service.runtime_limit).min().map(|within| match schedule {
        Some(_) => whole(within).to_string(),
        None => within.max(Duration::from_micros(1)).as_secs_f64().to_string(),
    });
    let limited = within.as_deref().map(|seconds| match &dates {
        None if schedule.is_none() => vec!["/usr/bin/perl", "-e", COMMAND, seconds],
        None => vec!["/usr/bin/perl", "-e", LIMITED, seconds],
        Some([stated, moved]) => vec!["/usr/bin/perl", "-e", DATED, "-e", LIMITED, stated, moved, seconds],
    });
    let words = limited.into_iter().flatten().chain([program.as_str()]).chain(arguments.iter().map(String::as_str)).collect::<Vec<_>>();
    if let Some(text) = words.iter().copied().chain(folder.as_deref()).chain(user.as_deref()).find(|text| text.contains('\0')) {
        return Err(unsupported(Field::Text, text.to_owned()));
    }
    let log = manager.text(&id.name, &manager.log_path(id))?;
    let files = limits.files.map(|files| Value::from(Dictionary::from_iter([("NumberOfFiles", files.get())])));
    let kept = match restart {
        Restart::Never => None,
        Restart::OnFailure => Some(Dictionary::from_iter(iter::once(("SuccessfulExit", false)).chain(schedule.as_ref().map(|_| ("AfterInitialDemand", true)))).into()),
        Restart::Always => Some(true.into()),
    };
    let stated = [
        ("EnvironmentVariables", manager.variables(service).map(|variables| Dictionary::from_iter(variables).into())),
        ("ExitTimeOut", Some(whole(stop.within).into())),
        ("HardResourceLimits", files.clone()),
        ("KeepAlive", kept),
        ("Label", Some(id.name.as_str().into())),
        ("LimitLoadToSessionType", Some(listed(sessions))),
        ("LowPriorityIO", background.then_some(true.into())),
        ("Nice", background.then_some(1.into())),
        ("ProgramArguments", Some(listed(&words))),
        ("RunAtLoad", Some((*background || schedule.is_none()).into())),
        ("SoftResourceLimits", files),
        ("StartCalendarInterval", timing),
        ("StandardErrorPath", Some(log.as_str().into())),
        ("StandardOutPath", Some(log.as_str().into())),
        ("UserName", user.as_deref().map(Value::from)),
        ("WorkingDirectory", folder.map(Value::from)),
    ];
    let mut written = Vec::new();
    let list = Dictionary::from_iter(stated.into_iter().filter_map(|(key, value)| Some((key, value?))));
    plist::to_writer_xml(&mut written, &list).map_err(io::Error::other)?;
    let bounded = logs.as_ref().map(serde_json::to_vec).transpose().map_err(io::Error::from)?;
    Ok(iter::once((manager.unit_path(id, *start), Entry::File(written))).chain(bounded.map(|bytes| (manager.state_path(id, "logs"), Entry::File(bytes)))).collect())
}

fn calendar_intervals(Recurrence { years, months, days, from_end, weekdays, hours, minutes, seconds }: Recurrence) -> Option<Vec<BTreeMap<&'static str, u16>>> {
    let each = |stated: Vec<u16>, every: RangeInclusive<u16>| if stated.is_empty() { every.collect() } else { stated };
    let dates = match (weekdays.as_slice(), months.as_slice(), days.as_slice()) {
        ([], [], []) => vec![vec![]],
        (weekdays, [], []) => weekdays.iter().map(|&weekday| vec![("Weekday", weekday)]).collect(),
        ([], [], days) if days.iter().all(|&day| day <= 28) => days.iter().map(|&day| vec![("Day", day)]).collect(),
        ([], ..) => {
            let dates = iproduct!(each(months, 1..=12), each(days, 1..=31)).filter(|&(month, day)| u32::from(day) <= days_in_month(2_024, month.into()));
            dates.map(|(month, day)| vec![("Month", month), ("Day", day)]).collect()
        }
        _ => return None,
    };
    let hours = match (hours.as_slice(), dates.iter().flatten().any(|&(unit, _)| unit == "Day")) {
        ([], false) => vec![None],
        _ => each(hours, 0..=23).into_iter().map(Some).collect(),
    };
    let rows = iproduct!(dates, hours, each(minutes, 0..=59)).map(|(date, hour, minute)| date.into_iter().chain(hour.map(|hour| ("Hour", hour))).chain([("Minute", minute)]).collect());
    (years.is_empty() && !from_end && seconds == [0]).then(|| rows.collect())
}

// --- [DECODING]

pub(crate) fn decode_settings(bytes: &[u8]) -> io::Result<Vec<(Difference, [String; 1])>> {
    let mut list = plist::from_bytes::<Dictionary>(bytes).map_err(|source| io::Error::new(ErrorKind::InvalidData, source))?;
    let malformed = || io::Error::new(ErrorKind::InvalidData, "launchd requires a dictionary of strings for EnvironmentVariables");
    let environment = list.remove("EnvironmentVariables").map(|value| value.into_dictionary().ok_or_else(malformed)).transpose()?;
    let variables = environment.into_iter().flatten().map(|(name, value)| Ok((Difference::Variable(name), [value.into_string().ok_or_else(malformed)?])));
    let settings = list.into_iter().map(|(name, value)| Ok((Difference::Setting(name), [serde_json::to_string(&value)?])));
    variables.chain(settings).collect()
}

pub(crate) fn command_words(bytes: &[u8]) -> Option<BTreeSet<String>> {
    let list = plist::from_bytes::<Dictionary>(bytes).ok()?;
    let arguments = list.get("ProgramArguments").and_then(Value::as_array).into_iter().flatten();
    list.get("Program").into_iter().chain(arguments).map(|word| word.as_string().map(str::to_owned)).collect()
}
