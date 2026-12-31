use core::fmt::Debug;
use core::num::NonZero;
use core::time::Duration;

use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "User or system service manager scope."))]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Scope {
    #[cfg_attr(feature = "schema", schemars(description = "Run under the current user's service manager."))]
    User,
    #[cfg_attr(feature = "schema", schemars(description = "Run under the system service manager."))]
    System,
}

impl Scope {
    pub const ALL: [Self; 2] = [Self::User, Self::System];
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Manager {
    Launchd,
    Systemd,
}

impl Manager {
    pub const LOCAL: Self = cfg_select! {
        target_os = "macos" => Self::Launchd,
        _ => Self::Systemd,
    };

    pub const fn default_path(self) -> &'static str {
        match self {
            Self::Launchd => "/usr/bin:/bin:/usr/sbin:/sbin",
            Self::Systemd => "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin",
        }
    }

    pub const fn honors(self, scope: Scope, field: Field) -> bool {
        match field {
            Field::User => matches!(scope, Scope::System),
            Field::OpenFiles => matches!((self, scope), (Self::Systemd, _) | (Self::Launchd, Scope::User)),
            Field::Logs => matches!(self, Self::Launchd),
            Field::EnvironmentFile | Field::Memory | Field::Cpus | Field::After | Field::Attempts | Field::Notify | Field::NotifyReload | Field::Watchdog | Field::StopSignal | Field::TimeZone =>
                matches!(self, Self::Systemd),
            Field::Text | Field::Environment | Field::Files | Field::WorkingDirectory | Field::Schedule => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "snake_case")]
pub enum Field {
    Text,
    Environment,
    EnvironmentFile,
    Files,
    User,
    WorkingDirectory,
    Memory,
    Cpus,
    OpenFiles,
    After,
    Attempts,
    #[display("readiness")]
    Notify,
    Watchdog,
    #[display("reload")]
    NotifyReload,
    StopSignal,
    Schedule,
    TimeZone,
    Logs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct Period {
    minutes: u16,
}

impl Period {
    pub(crate) const HOUR: u16 = 60;
    pub(crate) const DAY: u16 = 24 * Self::HOUR;
    pub(crate) const WEEK: u16 = 7 * Self::DAY;

    pub const fn from_mins(minutes: u16) -> Option<Self> {
        match minutes {
            step if Self::DAY.is_multiple_of(step) || (step.is_multiple_of(Self::HOUR) && Self::WEEK.is_multiple_of(step)) => Some(Self { minutes }),
            _ => None,
        }
    }

    pub const fn minutes(self) -> u16 { self.minutes }
}

impl TryFrom<u16> for Period {
    type Error = &'static str;

    fn try_from(minutes: u16) -> Result<Self, Self::Error> { Self::from_mins(minutes).ok_or("expected minutes that divide a day, or whole hours that divide a week") }
}

impl From<Period> for u16 {
    fn from(Period { minutes }: Period) -> Self { minutes }
}

impl From<Period> for Duration {
    fn from(Period { minutes }: Period) -> Self { Self::from_mins(minutes.into()) }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "When a daemon starts."))]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Start {
    #[cfg_attr(feature = "schema", schemars(description = "Start at system boot."))]
    Boot,
    #[cfg_attr(feature = "schema", schemars(description = "Start when the user signs in."))]
    Login,
    #[cfg_attr(feature = "schema", schemars(description = "Start on request."))]
    #[default]
    Manual,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "Restart policy after a daemon exits."))]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Restart {
    #[cfg_attr(feature = "schema", schemars(description = "Leave it stopped after exit."))]
    #[default]
    Never,
    #[cfg_attr(feature = "schema", schemars(description = "Restart after a failed exit."))]
    OnFailure,
    #[cfg_attr(feature = "schema", schemars(description = "Restart after every exit."))]
    Always,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "Maximum start attempts. Accepts a positive count or `unlimited`."))]
#[serde(rename_all = "lowercase", expecting = "expected `unlimited`, or a count above zero")]
pub enum Attempts {
    #[cfg_attr(feature = "schema", schemars(description = "Retry without an attempt limit."))]
    #[default]
    Unlimited,
    #[serde(untagged)]
    Count(NonZero<u32>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch {
    Start,
    Retire,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "Shutdown signal name without the `SIG` prefix."))]
#[serde(rename_all = "UPPERCASE")]
#[display(rename_all = "UPPERCASE")]
pub enum Signal {
    Hup = 1,
    Int = 2,
    Quit = 3,
    Kill = 9,
    Usr1 = 10,
    Usr2 = 12,
    Term = 15,
    Winch = 28,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(
    feature = "schema",
    derive(schemars::JsonSchema),
    schemars(rename = "Stop", bound = "Time: schemars::JsonSchema + Serialize + TryFrom<Duration, Error: Debug>", description = "Shutdown signal and time before forced termination.")
)]
#[serde(default, deny_unknown_fields, bound(deserialize = "Time: Deserialize<'de> + TryFrom<Duration, Error: Debug>"))]
pub struct Stop<Time = Duration> {
    #[cfg_attr(feature = "schema", schemars(description = "Initial shutdown signal. Defaults to `TERM` or the container image's stop signal."))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<Signal>,
    #[cfg_attr(feature = "schema", schemars(description = "Grace period before forced termination. Defaults to 10 seconds."))]
    pub within: Time,
}

impl Stop {
    pub const GRACE: Duration = Duration::from_secs(10);
}

impl<Time: TryFrom<Duration, Error: Debug>> Default for Stop<Time> {
    #[expect(clippy::expect_used, reason = "Every type that states a grace period holds ten seconds")]
    fn default() -> Self { Self { signal: None, within: Time::try_from(<Stop>::GRACE).expect("ten seconds") } }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "How a program takes up a changed file while it runs."))]
#[serde(rename_all = "lowercase")]
pub enum Reload {
    #[cfg_attr(
        feature = "schema",
        schemars(description = "Signal for its main process. Nothing reports when the program has handled it, so a readiness check right after it can still see the old state.")
    )]
    Signal(Signal),
    #[cfg_attr(feature = "schema", schemars(description = "Command that reloads it and fails when it cannot."))]
    Command(#[cfg_attr(feature = "schema", schemars(with = "Vec<String>", length(min = 1)))] NEVec<String>),
}

impl Default for Reload {
    fn default() -> Self { Self::Signal(Signal::Hup) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "How a daemon takes up a changed file while it runs."))]
#[serde(rename_all = "lowercase")]
pub enum ServiceReload {
    #[cfg_attr(feature = "schema", schemars(description = "Reload protocol of systemd 253 or later: `HUP`, answered by `RELOADING=1` and `READY=1`."))]
    Notify,
    #[serde(untagged)]
    Program(Reload),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "What a program needs when this file alone changes."))]
#[serde(rename_all = "lowercase")]
pub enum OnChange {
    #[cfg_attr(feature = "schema", schemars(description = "Restart it."))]
    #[default]
    Restart,
    #[cfg_attr(feature = "schema", schemars(description = "Reload it and leave it running."))]
    Reload,
    #[cfg_attr(feature = "schema", schemars(description = "Leave it running, as it watches the file."))]
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "Limits", description = "Resource limits for a native service."))]
#[serde(default, deny_unknown_fields)]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Limits<Size = NonZero<u64>> {
    #[cfg_attr(feature = "schema", schemars(description = "Maximum memory usage."))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<Size> = None,
    #[cfg_attr(feature = "schema", schemars(description = "Maximum CPU allocation."))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpus: Option<NonZero<u16>> = None,
    #[cfg_attr(feature = "schema", schemars(description = "Maximum open file descriptors."))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<NonZero<u32>> = None,
}

impl<Size> Default for Limits<Size> {
    fn default() -> Self { Self { .. } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(
    feature = "schema",
    derive(schemars::JsonSchema),
    schemars(rename = "Logs", bound = "Size: schemars::JsonSchema + Serialize + TryFrom<NonZero<u64>, Error: Debug>", description = "Log file limits for a Docker container or a launchd job.")
)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase", bound(deserialize = "Size: Deserialize<'de> + TryFrom<NonZero<u64>, Error: Debug>"))]
#[expect(clippy::struct_field_names, reason = "Each field is the key of the option it sets, `max-size` and `max-file`")]
pub struct Logs<Size = NonZero<u64>> {
    #[cfg_attr(feature = "schema", schemars(description = "Log size before rotation. Defaults to 50 MB."))]
    pub max_size: Size,
    #[cfg_attr(feature = "schema", schemars(description = "Maximum number of files including the active log. By default only the active log remains."))]
    pub max_files: NonZero<u32>,
}

impl<Size: TryFrom<NonZero<u64>, Error: Debug>> Default for Logs<Size> {
    #[expect(clippy::expect_used, reason = "Every type that states a size holds fifty megabytes")]
    fn default() -> Self { Self { max_size: Size::try_from(const { NonZero::new(50_000_000).unwrap() }).expect("fifty megabytes"), max_files: NonZero::<u32>::MIN } }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "What a ready service answers."))]
#[serde(rename_all = "camelCase")]
pub enum Check {
    #[display("port {_0}")]
    Tcp(NonZero<u16>),
    #[display("http://localhost:{port}{path}")]
    Http { port: NonZero<u16>, path: String },
    #[display("grpc://localhost:{port}/{}", service.as_deref().unwrap_or_default())]
    Grpc { port: NonZero<u16>, service: Option<String> },
    #[display("`{}`", _0.iter().format(" "))]
    Command(#[cfg_attr(feature = "schema", schemars(with = "Vec<String>", length(min = 1)))] NEVec<String>),
}
