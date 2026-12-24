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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "When a daemon or container starts."))]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Start {
    #[cfg_attr(feature = "schema", schemars(description = "Start at system boot."))]
    Boot,
    #[cfg_attr(feature = "schema", schemars(description = "Start when the user signs in."))]
    Login,
    #[cfg_attr(feature = "schema", schemars(description = "Start on request."))]
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "Restart policy after a daemon or container exits."))]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Restart {
    #[cfg_attr(feature = "schema", schemars(description = "Leave it stopped after exit."))]
    Never,
    #[cfg_attr(feature = "schema", schemars(description = "Restart after a failed exit."))]
    OnFailure,
    #[cfg_attr(feature = "schema", schemars(description = "Restart after every exit."))]
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "Maximum start attempts. Accepts a positive count or `unlimited`."))]
#[serde(rename_all = "lowercase", expecting = "`unlimited`, or a count above zero")]
pub enum Attempts {
    #[cfg_attr(feature = "schema", schemars(description = "Retry without an attempt limit."))]
    Unlimited,
    #[serde(untagged)]
    Count(NonZero<u32>),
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
    schemars(bound = "Time: schemars::JsonSchema + Serialize + From<Duration>", description = "Shutdown signal and time before forced termination.")
)]
#[serde(default, deny_unknown_fields, bound(deserialize = "Time: Deserialize<'de> + From<Duration>"))]
pub struct Stop<Time = Duration> {
    #[cfg_attr(feature = "schema", schemars(description = "Initial shutdown signal. Defaults to `TERM` or the container image's stop signal."))]
    pub signal: Option<Signal>,
    #[cfg_attr(feature = "schema", schemars(description = "Grace period before forced termination. Defaults to 10 seconds."))]
    pub within: Time,
}

impl<Time: From<Duration>> Default for Stop<Time> {
    fn default() -> Self { Self { signal: None, within: Duration::from_secs(10).into() } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "Resource limits for a native service."))]
#[serde(deny_unknown_fields)]
pub struct Limits<Size = NonZero<u64>> {
    #[cfg_attr(feature = "schema", schemars(description = "Maximum memory usage."))]
    pub memory: Option<Size>,
    #[cfg_attr(feature = "schema", schemars(description = "Maximum CPU allocation."))]
    pub cpus: Option<NonZero<u16>>,
    #[cfg_attr(feature = "schema", schemars(description = "Maximum open file descriptors."))]
    pub files: Option<NonZero<u32>>,
}

impl<Size> Default for Limits<Size> {
    fn default() -> Self { Self { memory: None, cpus: None, files: None } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(
    feature = "schema",
    derive(schemars::JsonSchema),
    schemars(bound = "Size: schemars::JsonSchema + Serialize + From<NonZero<u64>>", description = "Log file limits for a Docker container or a launchd job.")
)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase", bound(deserialize = "Size: Deserialize<'de> + From<NonZero<u64>>"))]
#[expect(clippy::struct_field_names, reason = "Each field is the key of the option it sets, `max-size` and `max-file`")]
pub struct Logs<Size = NonZero<u64>> {
    #[cfg_attr(feature = "schema", schemars(description = "Log size before rotation. Defaults to 50 MB."))]
    pub max_size: Size,
    #[cfg_attr(feature = "schema", schemars(description = "Maximum number of files including the active log. By default only the active log remains."))]
    pub max_files: NonZero<u32>,
}

impl<Size: From<NonZero<u64>>> Default for Logs<Size> {
    fn default() -> Self { Self { max_size: const { NonZero::new(50_000_000).unwrap() }.into(), max_files: NonZero::<u32>::MIN } }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "What a ready service answers."))]
#[serde(rename_all = "camelCase")]
pub enum Check {
    #[display("port {_0}")]
    Tcp(NonZero<u16>),
    #[display("http://localhost:{port}{path}")]
    Http { port: NonZero<u16>, path: String },
    #[display("`{}`", _0.iter().format(" "))]
    Command(#[cfg_attr(feature = "schema", schemars(with = "Vec<String>", length(min = 1)))] NEVec<String>),
}
