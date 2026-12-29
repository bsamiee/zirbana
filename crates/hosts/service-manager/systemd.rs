use core::{fmt, iter, time::Duration};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::Deserialize;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::{Content, Entry, assignments};

use crate::errors::{ServiceError, duration};
use crate::manager::ServiceManager;
use crate::plan::Difference;
use crate::schedule::{Recurrence, Timing};
use crate::service::{Activation, FileKind, Readiness, Service, ServiceId};
use crate::supervision::{Attempts, Field, Limits, Reload, Restart, Scope, ServiceReload};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod bus;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvironmentUpdate {
    Missing,
    Unrelated,
    Updated,
}

struct Directive {
    section: String,
    name: String,
    value: String,
}

struct Unit(Vec<Directive>);

impl FromIterator<(&'static str, &'static str, String)> for Unit {
    fn from_iter<Rows: IntoIterator<Item = (&'static str, &'static str, String)>>(rows: Rows) -> Self {
        Self(rows.into_iter().map(|(section, name, value)| Directive { section: section.to_owned(), name: name.to_owned(), value }).collect())
    }
}

impl From<&str> for Unit {
    fn from(text: &str) -> Self {
        let lines = text.lines().map(|line| line.trim_start_matches('\u{feff}')).filter(|line| !line.trim_start().starts_with(['#', ';'])).map(Cow::Borrowed);
        let joined = lines.coalesce(|line, next| match line.strip_suffix('\\') {
            Some(prefix) if prefix.bytes().rev().take_while(|&byte| byte == b'\\').count().is_multiple_of(2) => Ok(Cow::Owned(format!("{prefix} {next}"))),
            _ => Err((line, next)),
        });
        let directives = joined.scan(String::new(), |section, line| match (line.trim(), line.split_once('=')) {
            (header, _) if header.starts_with('[') && header.ends_with(']') => {
                header.trim_matches(['[', ']']).clone_into(section);
                Some(None)
            }
            (_, Some((name, value))) => Some(Some(Directive { section: section.clone(), name: name.trim().to_owned(), value: value.to_owned() })),
            (_, None) => Some(None),
        });
        Self(directives.flatten().collect())
    }
}

impl fmt::Display for Unit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sections = self.0.chunk_by(|one, next| one.section == next.section);
        let written = sections.map(|directives| {
            let header = directives.first().map_or_default(|directive| directive.section.as_str());
            format!("[{header}]\n{}\n", directives.iter().format_with("\n", |Directive { name, value, .. }, write| write(&format_args!("{name}={value}"))))
        });
        written.format("\n").fmt(formatter)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [UNITS]

pub(crate) fn render_units(manager: &ServiceManager, service: &Service) -> Result<BTreeMap<PathBuf, Entry>, ServiceError> {
    let Service { id, user, limits: Limits { memory, cpus, files }, after, start, schedule, background, restart, attempts, readiness, reload, stop, .. } = service;
    let text = |value: &str| setting(manager, id, value);
    let environment = manager.variables(service).map(|variables| (manager.state_path(id, "env"), Entry::File(environment_file(variables).into_bytes())));
    let environment_path = |path: &Path| {
        path.is_absolute().ok_or_else(|| manager.unsupported(&id.name, Field::EnvironmentFile, path.display().to_string()))?;
        text(&escape_glob(&manager.text(&id.name, path)?))
    };
    let (command, folder) = manager.execution(service)?;
    let kind = match (schedule, reload, readiness) {
        (Some(_), ..) => "oneshot",
        (None, ServiceReload::Notify, _) => "notify-reload",
        (None, ServiceReload::Program(_), Some(Readiness::Notify { .. })) => "notify",
        (None, ServiceReload::Program(_), Some(Readiness::Check { .. }) | None) => "exec",
    };
    let checker = match readiness {
        Some(Readiness::Check { runner, .. }) => runner.split_first().map(|command| encode_exec(manager, id, command)).transpose()?,
        Some(Readiness::Notify { .. }) | None => None,
    };
    let reloader = match reload {
        ServiceReload::Program(Reload::Command(words)) => Some(encode_exec(manager, id, words.split_first())?),
        ServiceReload::Program(Reload::Signal(_)) | ServiceReload::Notify => None,
    };
    let start_limit = schedule.as_ref().map_or_else(|| Readiness::start_limit(readiness.as_ref()), |schedule| service.runtime_limit.map_or(schedule.within, |limit| limit.min(schedule.within)));
    let network = (id.scope == Scope::System).then(|| "network-online.target".to_owned());
    let ordered = after.iter().map(|before| format!("{before}.service")).chain(network).flat_map(|before| [("After", before.clone()), ("Wants", before)]);
    let (burst, interval) = match attempts {
        Attempts::Unlimited => (None, "0"),
        Attempts::Count(count) => (Some(("StartLimitBurst", count.to_string())), "infinity"),
    };
    let conditions = ordered.chain(burst).chain([("StartLimitIntervalSec", interval.to_owned())]);
    let settings = [
        ("Type", Some(kind.to_owned())),
        ("ExecStartPost", checker),
        ("TimeoutStartSec", Some(duration_setting(start_limit))),
        ("ExecStart", Some(encode_exec(manager, id, command.split_first())?)),
        ("ExecReload", reloader),
        ("EnvironmentFile", environment.as_ref().map(|(path, _)| environment_path(path)).transpose()?),
        ("EnvironmentFile", service.environment_file.as_deref().map(environment_path).transpose()?),
        ("WorkingDirectory", folder.as_deref().map(text).transpose()?),
        ("User", user.as_deref().map(text).transpose()?),
        ("MemoryMax", memory.map(|bytes| bytes.to_string())),
        ("CPUQuota", cpus.map(|count| format!("{}%", u32::from(count.get()) * 100))),
        ("LimitNOFILE", files.map(|limit| limit.to_string())),
        ("Nice", background.then(|| "1".to_owned())),
        ("IOSchedulingClass", background.then(|| "idle".to_owned())),
        ("StandardOutput", Some("journal".to_owned())),
        ("StandardError", Some("journal".to_owned())),
        ("RuntimeMaxSec", service.runtime_limit.filter(|_| schedule.is_none()).map(duration_setting)),
        ("RemainAfterExit", (service.retain_exit && schedule.is_none()).then(|| "yes".to_owned())),
        (
            "Restart",
            Some(match restart {
                Restart::Never => "no".to_owned(),
                Restart::OnFailure | Restart::Always => restart.to_string(),
            }),
        ),
        ("RestartSec", Some("1s".to_owned())),
        ("RestartSteps", Some("5".to_owned())),
        ("RestartMaxDelaySec", Some("32s".to_owned())),
        ("KillSignal", stop.signal.map(|signal| format!("SIG{signal}"))),
        ("TimeoutStopSec", Some(duration_setting(stop.within))),
    ];
    let unit = manager.unit_path(id, *start);
    let activated = if schedule.is_some() { unit.with_extension("timer") } else { unit.clone() };
    let enabled = (*start == Activation::Automatic).then(|| wants_link(&activated, id.scope));
    let install = enabled.as_ref().map(|_| ("Install", "WantedBy", install_target(&activated, id.scope).to_owned()));
    let run = conditions.map(|(name, value)| ("Unit", name, value)).chain(settings.into_iter().filter_map(|(name, value)| Some(("Service", name, value?))));
    let units = match schedule {
        Some(schedule) => {
            let timer = timer_settings(manager, id, &schedule.timing)?.into_iter().map(|(name, value)| ("Timer", name, value));
            vec![(unit, run.collect::<Unit>()), (activated.clone(), timer.chain(install).collect())]
        }
        None => vec![(unit, run.chain(install).collect())],
    };
    let written = units.into_iter().map(|(path, directives)| (path, Entry::File(directives.to_string().into_bytes())));
    Ok(written.chain(environment).chain(enabled.map(|link| (link, Entry::Link(activated)))).collect())
}

fn timer_settings(manager: &ServiceManager, id: &ServiceId, timing: &Timing) -> Result<Vec<(&'static str, String)>, ServiceError> {
    let zone = match timing {
        Timing::Calendar { zone, .. } => zone.as_ref().map(|zone| zone.iana_name().ok_or_else(|| manager.unsupported(&id.name, Field::TimeZone, format!("{zone:?}")))).transpose()?,
        Timing::Interval(_) => Some("UTC"),
    };
    let recurrences = timing.entries(&id.name, |recurrence| Some([recurrence])).map_err(|rules| manager.unsupported(&id.name, Field::Schedule, rules))?;
    let accuracy = recurrences.iter().any(|recurrence| recurrence.seconds != [0]).then(|| ("AccuracySec", "1us".to_owned()));
    let events = recurrences.iter().map(|recurrence| ("OnCalendar", calendar_event(recurrence, zone)));
    Ok(events.chain(accuracy).chain([("Persistent", "true".to_owned())]).collect())
}

pub(crate) fn wants_link(unit: &Path, scope: Scope) -> PathBuf { unit.with_file_name(format!("{}.wants", install_target(unit, scope))).join(unit.file_name().unwrap_or_default()) }

fn install_target(unit: &Path, scope: Scope) -> &'static str {
    match (FileKind::of(unit), scope) {
        (Some(FileKind::Timer), _) => "timers.target",
        (_, Scope::User) => "default.target",
        (_, Scope::System) => "multi-user.target",
    }
}

fn calendar_event(Recurrence { years, months, days, from_end, weekdays, hours, minutes, seconds }: &Recurrence, zone: Option<&str>) -> String {
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let [years, months, days, hours, minutes, seconds] = [years, months, days, hours, minutes, seconds].map(|unit| match unit.as_slice() {
        [] => "*".to_owned(),
        values => {
            let runs = values.iter().map(|&value| value..=value).coalesce(|run, next| if run.end() + 1 == *next.start() { Ok(*run.start()..=*next.end()) } else { Err((run, next)) });
            runs.map(|run| [run.start(), run.end()].into_iter().dedup().map(|value| format!("{value:02}")).join("..")).join(",")
        }
    });
    let weekdays = (!weekdays.is_empty()).then(|| weekdays.iter().filter_map(|&day| WEEKDAYS.get(usize::from(day))).join(","));
    let clock = format!("{years}-{months}{}{days} {hours}:{minutes}:{seconds}", if *from_end { '~' } else { '-' });
    iter::chain(weekdays.as_deref(), [clock.as_str()]).chain(zone).join(" ")
}

fn duration_setting(within: Duration) -> String { duration(Duration::from_micros(u64::try_from(within.as_micros()).unwrap_or(u64::MAX).clamp(1, u64::MAX >> 1))) }

// --- [SERIALIZATION]

fn environment_file(variables: BTreeMap<impl AsRef<str>, impl AsRef<str>>) -> String {
    variables.into_iter().format_with("", |(key, value), write| write(&format_args!("{}=\"{}\"\n", key.as_ref(), value.as_ref().replace('\\', r"\\").replace('"', r#"\""#)))).to_string()
}

impl ServiceManager {
    pub async fn update_systemd_environment<E: From<ServiceError>>(
        &self,
        id: &ServiceId,
        program: Option<&Path>,
        key: &str,
        update: impl FnOnce(&str) -> Result<Option<String>, E>,
    ) -> Result<EnvironmentUpdate, E> {
        let path = self.state_path(id, "env");
        let privilege = Privilege::from(id.scope);
        let opened = self.machine.read(&path, privilege).await.map_err(ServiceError::from)?;
        let Some(raw) = opened else { return Ok(EnvironmentUpdate::Missing) };
        let mut variables = assignments(&raw).map_err(ServiceError::from)?;
        let Some(previous) = variables.get_mut(key) else { return Ok(EnvironmentUpdate::Missing) };
        let Some(next) = update(previous)? else { return Ok(EnvironmentUpdate::Unrelated) };
        if let Some(program) = program {
            self.move_systemd_program(id, program, privilege).await?;
        }
        if *previous != next {
            *previous = next;
            self.machine.place([(path.as_path(), Content::file(environment_file(variables).into_bytes(), 0o600))], privilege).await.map_err(ServiceError::from)?;
        }
        Ok(EnvironmentUpdate::Updated)
    }

    async fn move_systemd_program(&self, id: &ServiceId, program: &Path, privilege: Privilege) -> Result<(), ServiceError> {
        let path = self.unit_path(id, Activation::Automatic);
        let malformed = || self.unsupported(&id.name, Field::Text, path.display().to_string());
        let installed = self.machine.read(&path, privilege).await?.ok_or_else(malformed)?;
        let mut unit = Unit::from(str::from_utf8(&installed).map_err(|_| malformed())?);
        let start = unit.0.iter_mut().find(|directive| directive.name == "ExecStart").ok_or_else(malformed)?;
        let words = command_arguments(&start.value).ok_or_else(malformed)?;
        let [former, arguments @ ..] = words.as_slice() else { return Err(malformed()) };
        let program = self.text(&id.name, program)?;
        if *former != program {
            start.value = encode_exec(self, id, (&program, arguments))?;
            let content = Content::file(unit.to_string().into_bytes(), 0o644);
            self.machine.place([(path, content)], privilege).await?;
        }
        self.connect(id.scope, privilege, None).await?.ok_or_else(|| self.offline(id.scope))?.reload_units().await
    }
}

fn escape_glob(path: &str) -> String { path.chars().flat_map(|character| matches!(character, '*' | '?' | '[' | '\\').then_some('\\').into_iter().chain([character])).collect() }

fn setting(manager: &ServiceManager, id: &ServiceId, value: &str) -> Result<String, ServiceError> {
    let is_continued = !value.bytes().rev().take_while(|&byte| byte == b'\\').count().is_multiple_of(2);
    let is_kept = !value.is_empty() && value.trim_ascii() == value && !value.contains(['\n', '\r', '\0']) && !is_continued;
    is_kept.then(|| value.replace('%', "%%")).ok_or_else(|| manager.unsupported(&id.name, Field::Text, value.to_owned()))
}

fn encode_exec(manager: &ServiceManager, id: &ServiceId, (program, arguments): (&String, &[String])) -> Result<String, ServiceError> {
    let refused = (!is_executable(program)).then_some(program).or_else(|| arguments.iter().find(|argument| argument.contains('\0')));
    refused.map_or_else(|| Ok(command_line(iter::once(program).chain(arguments))), |found| Err(manager.unsupported(&id.name, Field::Text, found.clone())))
}

fn command_line(words: impl IntoIterator<Item: AsRef<str>>) -> String {
    format!(":{}", words.into_iter().map(|word| serde_json::Value::from(word.as_ref()).to_string().replace('%', "%%")).format(" "))
}

pub(crate) fn decode_settings(unit: &[u8]) -> Vec<(Difference, [String; 1])> {
    let Unit(directives) = Unit::from(&*String::from_utf8_lossy(unit));
    let settings = directives.into_iter().map(|Directive { section, name, value }| {
        let setting = match name.as_str() {
            "Environment" => Difference::Variable("Environment=".to_owned()),
            "ExecReload" => Difference::Reload,
            "TimeoutStartSec" => Difference::StartLimit,
            _ => Difference::Setting(name),
        };
        (setting, [format!("[{section}] {value}")])
    });
    settings.collect()
}

pub(crate) fn command_words(unit: &[u8]) -> Option<BTreeSet<String>> {
    let Unit(directives) = str::from_utf8(unit).ok()?.into();
    let commands = directives.iter().filter(|directive| directive.name.starts_with("Exec")).map(|directive| command_arguments(&directive.value));
    let words = commands.collect::<Option<Vec<_>>>()?.into_iter().flatten().collect::<BTreeSet<_>>();
    (!words.is_empty()).then_some(words)
}

fn command_arguments(value: &str) -> Option<Vec<String>> {
    let mut reader = serde_json::Deserializer::from_str(value.strip_prefix(':')?);
    let words = iter::from_fn(|| reader.end().is_err().then(|| String::deserialize(&mut reader)));
    let words = words.map(|word| Some(word.ok()?.replace("%%", "%"))).collect::<Option<Vec<_>>>()?;
    (command_line(&words) == value).then_some(words)
}

fn is_executable(program: &str) -> bool {
    let (folder, name) = program.rsplit_once('/').unwrap_or(("/", program));
    (folder.is_empty() || folder.starts_with('/'))
        && !matches!(name, "" | "." | "..")
        && !program.starts_with(['-', '@', '+', '!', '|'])
        && !program.contains(|character: char| character.is_ascii_control() || matches!(character, '"' | '\'' | '\\'))
}
