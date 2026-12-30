use core::num::NonZero;
use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::NEVec;

use super::{Directive, UnitName, command_line, is_executable, quoted};
use crate::schedule::duration;
use crate::supervision::{Restart, Signal};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SETTINGS]

pub(super) trait Setting {
    fn encode(&self) -> Result<Vec<String>, String>;
}

macro_rules! displayed {
    ($($value:ty),+ $(,)?) => { $(
        impl Setting for $value {
            fn encode(&self) -> Result<Vec<String>, String> { Ok(vec![self.to_string()]) }
        }
    )+ };
}

impl<T: Setting> Setting for Option<T> {
    fn encode(&self) -> Result<Vec<String>, String> { self.iter().map(T::encode).flatten_ok().collect() }
}

impl<T: Setting> Setting for Vec<T> {
    fn encode(&self) -> Result<Vec<String>, String> { self.iter().map(T::encode).flatten_ok().collect() }
}

impl Setting for BTreeSet<UnitName> {
    fn encode(&self) -> Result<Vec<String>, String> { self.iter().map(UnitName::checked).collect() }
}

impl Setting for BTreeSet<PathBuf> {
    fn encode(&self) -> Result<Vec<String>, String> { self.iter().map(|path| absolute(path).map(quoted)).collect() }
}

impl Setting for String {
    fn encode(&self) -> Result<Vec<String>, String> { text(self).map(|value| vec![value]) }
}

impl Setting for PathBuf {
    fn encode(&self) -> Result<Vec<String>, String> { text(absolute(self)?).map(|value| vec![value]) }
}

impl Setting for Duration {
    fn encode(&self) -> Result<Vec<String>, String> {
        let microseconds = u64::try_from(self.as_micros()).unwrap_or(u64::MAX).min(u64::MAX >> 1);
        Ok(vec![duration(Self::from_micros(microseconds))])
    }
}

impl Setting for UnitName {
    fn encode(&self) -> Result<Vec<String>, String> { self.checked().map(|name| vec![name]) }
}

impl Setting for Signal {
    fn encode(&self) -> Result<Vec<String>, String> { Ok(vec![format!("SIG{self}")]) }
}

impl Setting for Restart {
    fn encode(&self) -> Result<Vec<String>, String> {
        Ok(vec![match self {
            Self::Never => "no".to_owned(),
            Self::OnFailure | Self::Always => self.to_string(),
        }])
    }
}

impl Setting for BTreeMap<String, String> {
    fn encode(&self) -> Result<Vec<String>, String> {
        let assignment = |(name, value): (&String, &String)| (!value.contains('\0')).ok_or_else(|| value.clone()).map(|()| quoted(&format!("{name}={value}")));
        self.iter().map(assignment).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit<T> {
    At(T),
    Infinity,
}

impl<T: Setting> Setting for Limit<T> {
    fn encode(&self) -> Result<Vec<String>, String> {
        match self {
            Self::At(limit) => limit.encode(),
            Self::Infinity => Ok(vec!["infinity".to_owned()]),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exec {
    pub command: NEVec<String>,
    pub ignores_failure: bool = false,
}

impl From<NEVec<String>> for Exec {
    fn from(command: NEVec<String>) -> Self { Self { command, .. } }
}

impl Setting for Exec {
    fn encode(&self) -> Result<Vec<String>, String> {
        let (program, arguments) = self.command.split_first();
        let refused = (!is_executable(program)).then_some(program).or_else(|| arguments.iter().find(|argument| argument.contains('\0')));
        refused.map_or_else(|| Ok(vec![tolerated(self.ignores_failure, &command_line(iter::once(program).chain(arguments)))]), |word| Err(word.clone()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentFile {
    pub path: PathBuf,
    pub is_optional: bool = false,
}

impl Setting for EnvironmentFile {
    fn encode(&self) -> Result<Vec<String>, String> {
        let path = absolute(&self.path)?.chars().flat_map(|character| matches!(character, '*' | '?' | '[' | '\\').then_some('\\').into_iter().chain([character])).collect::<String>();
        text(&path).map(|path| vec![tolerated(self.is_optional, &path)])
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MountOptions(pub Vec<String>);

impl Setting for MountOptions {
    fn encode(&self) -> Result<Vec<String>, String> { self.0.first().map(|_| text(&self.0.join(","))).into_iter().collect() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display("{_0}%")]
pub struct Percent(pub NonZero<u32>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum ServiceType {
    Simple,
    Exec,
    Forking,
    Oneshot,
    Dbus,
    Notify,
    NotifyReload,
    Idle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum NotifyAccess {
    None,
    Main,
    Exec,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum KillMode {
    ControlGroup,
    Mixed,
    Process,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum IoSchedulingClass {
    Realtime,
    BestEffort,
    Idle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum StandardOutput {
    Inherit,
    Journal,
    Null,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum FileProtection {
    #[display("yes")]
    ReadOnly,
    #[display("full")]
    Full,
    #[display("strict")]
    Strict,
}

displayed!(bool, i8, FileProtection, IoSchedulingClass, KillMode, NonZero<u32>, NonZero<u64>, NotifyAccess, Percent, ServiceType, StandardOutput, u64);

// --- [SECTIONS]

macro_rules! sections {
    ($($unit:ident $(($name:ident))? holds $section:ident { $($field:ident: $value:ty $(= $default:expr)? => $directive:ident,)+ })+) => { $(
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct $unit {
            $(pub $name: String,)?
            $(pub $field: $value $(= $default)?,)+
        }

        impl $unit {
            pub(super) fn directives(&self) -> Result<Vec<Directive>, String> {
                let settings = [$((stringify!($directive), self.$field.encode())),+];
                let directive = |name: &str, value| Directive { section: stringify!($section).to_owned(), name: name.to_owned(), value };
                settings.into_iter().map(|(name, values)| Ok(values?.into_iter().map(move |value| directive(name, value)))).flatten_ok().collect()
            }
        }
    )+ };
}

sections! {
    UnitOptions holds Unit {
        description: Option<String> = None => Description,
        wants: BTreeSet<UnitName> = BTreeSet::new() => Wants,
        requires: BTreeSet<UnitName> = BTreeSet::new() => Requires,
        requisite: BTreeSet<UnitName> = BTreeSet::new() => Requisite,
        binds_to: BTreeSet<UnitName> = BTreeSet::new() => BindsTo,
        part_of: BTreeSet<UnitName> = BTreeSet::new() => PartOf,
        upholds: BTreeSet<UnitName> = BTreeSet::new() => Upholds,
        conflicts: BTreeSet<UnitName> = BTreeSet::new() => Conflicts,
        before: BTreeSet<UnitName> = BTreeSet::new() => Before,
        after: BTreeSet<UnitName> = BTreeSet::new() => After,
        on_failure: BTreeSet<UnitName> = BTreeSet::new() => OnFailure,
        reload_propagated_from: BTreeSet<UnitName> = BTreeSet::new() => ReloadPropagatedFrom,
        requires_mounts_for: BTreeSet<PathBuf> = BTreeSet::new() => RequiresMountsFor,
        wants_mounts_for: BTreeSet<PathBuf> = BTreeSet::new() => WantsMountsFor,
        default_dependencies: Option<bool> = None => DefaultDependencies,
        stop_when_unneeded: Option<bool> = None => StopWhenUnneeded,
        condition_path_exists: Vec<PathBuf> = Vec::new() => ConditionPathExists,
        assert_path_exists: Vec<PathBuf> = Vec::new() => AssertPathExists,
        start_limit_interval: Option<Limit<Duration>> = None => StartLimitIntervalSec,
        start_limit_burst: Option<NonZero<u32>> = None => StartLimitBurst,
    }

    AutomountUnit holds Automount {
        r#where: PathBuf => Where,
        idle_timeout: Option<Duration> = None => TimeoutIdleSec,
    }

    MountUnit holds Mount {
        what: String => What,
        r#where: PathBuf => Where,
        r#type: Option<String> = None => Type,
        options: MountOptions = MountOptions(Vec::new()) => Options,
        timeout: Option<Limit<Duration>> = None => TimeoutSec,
        lazy_unmount: Option<bool> = None => LazyUnmount,
        force_unmount: Option<bool> = None => ForceUnmount,
    }

    ServiceUnit(name) holds Service {
        r#type: ServiceType = ServiceType::Exec => Type,
        exec_condition: Vec<Exec> = Vec::new() => ExecCondition,
        exec_start_pre: Vec<Exec> = Vec::new() => ExecStartPre,
        exec_start: Vec<Exec> => ExecStart,
        exec_start_post: Vec<Exec> = Vec::new() => ExecStartPost,
        exec_reload: Vec<Exec> = Vec::new() => ExecReload,
        exec_stop: Vec<Exec> = Vec::new() => ExecStop,
        exec_stop_post: Vec<Exec> = Vec::new() => ExecStopPost,
        remain_after_exit: Option<bool> = None => RemainAfterExit,
        restart: Option<Restart> = None => Restart,
        restart_delay: Option<Duration> = None => RestartSec,
        restart_steps: Option<NonZero<u32>> = None => RestartSteps,
        restart_max_delay: Option<Duration> = None => RestartMaxDelaySec,
        timeout_start: Option<Limit<Duration>> = None => TimeoutStartSec,
        timeout_stop: Option<Limit<Duration>> = None => TimeoutStopSec,
        runtime_max: Option<Limit<Duration>> = None => RuntimeMaxSec,
        watchdog: Option<Duration> = None => WatchdogSec,
        notify_access: Option<NotifyAccess> = None => NotifyAccess,
        kill_mode: Option<KillMode> = None => KillMode,
        kill_signal: Option<Signal> = None => KillSignal,
        environment: BTreeMap<String, String> = BTreeMap::new() => Environment,
        environment_files: Vec<EnvironmentFile> = Vec::new() => EnvironmentFile,
        working_directory: Option<PathBuf> = None => WorkingDirectory,
        runtime_directory: Vec<String> = Vec::new() => RuntimeDirectory,
        state_directory: Vec<String> = Vec::new() => StateDirectory,
        user: Option<String> = None => User,
        group: Option<String> = None => Group,
        dynamic_user: Option<bool> = None => DynamicUser,
        no_new_privileges: Option<bool> = None => NoNewPrivileges,
        private_tmp: Option<bool> = None => PrivateTmp,
        protect_home: Option<bool> = None => ProtectHome,
        protect_system: Option<FileProtection> = None => ProtectSystem,
        slice: Option<UnitName> = None => Slice,
        delegate: Option<bool> = None => Delegate,
        memory_max: Option<Limit<NonZero<u64>>> = None => MemoryMax,
        cpu_quota: Option<Percent> = None => CPUQuota,
        tasks_max: Option<Limit<NonZero<u64>>> = None => TasksMax,
        limit_core: Option<Limit<u64>> = None => LimitCORE,
        limit_nofile: Option<Limit<NonZero<u64>>> = None => LimitNOFILE,
        limit_nproc: Option<Limit<u64>> = None => LimitNPROC,
        nice: Option<i8> = None => Nice,
        io_scheduling_class: Option<IoSchedulingClass> = None => IOSchedulingClass,
        standard_output: Option<StandardOutput> = None => StandardOutput,
        standard_error: Option<StandardOutput> = None => StandardError,
    }

    SliceUnit(name) holds Slice {
        memory_max: Option<Limit<NonZero<u64>>> = None => MemoryMax,
        cpu_quota: Option<Percent> = None => CPUQuota,
        tasks_max: Option<Limit<NonZero<u64>>> = None => TasksMax,
    }

    TimerUnit(name) holds Timer {
        on_active: Option<Duration> = None => OnActiveSec,
        on_boot: Option<Duration> = None => OnBootSec,
        on_unit_active: Option<Duration> = None => OnUnitActiveSec,
        on_unit_inactive: Option<Duration> = None => OnUnitInactiveSec,
        on_calendar: Vec<String> = Vec::new() => OnCalendar,
        accuracy: Option<Duration> = None => AccuracySec,
        randomized_delay: Option<Duration> = None => RandomizedDelaySec,
        persistent: Option<bool> = None => Persistent,
        unit: Option<UnitName> = None => Unit,
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn tolerated(is_failure_ignored: bool, value: &str) -> String { is_failure_ignored.then_some("-").into_iter().chain([value]).collect() }

fn text(value: &str) -> Result<String, String> {
    let is_continued = !value.bytes().rev().take_while(|&byte| byte == b'\\').count().is_multiple_of(2);
    let is_whole = !value.is_empty() && value.trim_ascii() == value && !value.contains(['\n', '\r', '\0']) && !is_continued;
    is_whole.ok_or_else(|| value.to_owned()).map(|()| value.replace('%', "%%"))
}

fn absolute(path: &Path) -> Result<&str, String> { path.to_str().filter(|_| path.is_absolute()).ok_or_else(|| path.display().to_string()) }
