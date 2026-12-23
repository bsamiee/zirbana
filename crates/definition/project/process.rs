use core::cmp::Ordering;
use core::fmt;
use core::num::{NonZero, TryFromIntError};
use core::str::FromStr;
use std::borrow::Cow;

use http::uri::{InvalidUri, PathAndQuery};
use nonempty_collections::NEVec;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::value::MapAccessDeserializer;
use serde::de::{Error, MapAccess, Unexpected, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_with::de::DeserializeAsWrap;
use serde_with::{DeserializeAs, DeserializeFromStr, SerializeDisplay};

use crate::contract::Role;
use crate::errors::{Refusal, Rule};
use crate::measure::Duration;
use crate::wire::{ExternallyTagged, Tagged, Text, read};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Port: Copy + Into<Option<NonZero<u16>>> {
    const RULE: Rule;

    fn stated(port: Option<NonZero<u16>>) -> Option<Self>;
}

impl Port for Option<NonZero<u16>> {
    const RULE: Rule = Rule::Http;

    fn stated(port: Option<NonZero<u16>>) -> Option<Self> { Some(port) }
}

impl Port for NonZero<u16> {
    const RULE: Rule = Rule::HttpPort;

    fn stated(port: Option<NonZero<u16>>) -> Option<Self> { port }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "When a kept thing starts.")]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Start {
    #[schemars(description = "With its computer.")]
    Boot,
    #[schemars(description = "With its user's login.")]
    Login,
    #[schemars(description = "At a stated act alone.")]
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "Whether a kept thing starts again after it exits.")]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Restart {
    #[schemars(description = "Not after any exit.")]
    Never,
    #[schemars(description = "After it exits with a failure.")]
    OnFailure,
    #[schemars(description = "After any exit.")]
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "A signal that asks a program to stop, by its name without `SIG`.")]
#[serde(rename_all = "UPPERCASE")]
#[display(rename_all = "UPPERCASE")]
pub enum Signal {
    Hup,
    Int,
    Quit,
    Kill,
    Usr1,
    Usr2,
    Term,
    Winch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "What renews an expiring container's time.")]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Renew {
    #[schemars(description = "An act through the engine, or traffic of the container.")]
    Activity,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema, strum::EnumString, strum::AsRefStr)]
#[schemars(description = "How many starts a supervisor tries: a count, or no limit.")]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Attempts {
    #[schemars(description = "No limit.")]
    Unlimited,
    #[serde(untagged)]
    #[strum(disabled)]
    Count(NonZero<u32>),
}

impl<'de> Deserialize<'de> for Attempts {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        struct Counted;

        impl Visitor<'_> for Counted {
            type Value = Attempts;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "`{}`, or a count above zero", Attempts::Unlimited.as_ref()) }

            fn visit_str<E>(self, v: &str) -> Result<Attempts, E>
            where E: Error {
                v.parse().map_err(|strum::ParseError::VariantNotFound| E::invalid_value(Unexpected::Str(v), &self))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Attempts, E>
            where E: Error {
                match u32::try_from(v).map(NonZero::new) {
                    Ok(Some(count)) => Ok(Attempts::Count(count)),
                    Ok(None) | Err(TryFromIntError { .. }) => Err(E::invalid_value(Unexpected::Unsigned(v), &self)),
                }
            }
        }

        deserializer.deserialize_any(Counted)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, derive_more::Display)]
pub struct HttpPath(PathAndQuery);

impl HttpPath {
    pub(crate) fn has_query(&self) -> bool { self.0.query().is_some() }

    #[must_use]
    pub const fn from_static(path: &'static str) -> Self {
        assert!(matches!(path.as_bytes(), [b'/', ..]), "a path from `/`");
        Self(PathAndQuery::from_static(path))
    }
}

pub(crate) fn optional_route_path<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<HttpPath>, D::Error> {
    let path = Option::<HttpPath>::deserialize(deserializer)?;
    match path {
        Some(path) if path.has_query() => Err(D::Error::custom(Refusal::Value { rule: Rule::RoutePath, found: path.to_string() })),
        path => Ok(path),
    }
}

impl FromStr for HttpPath {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let spoken = s.starts_with('/') && !s.chars().any(|character| character.is_whitespace() || character.is_control());
        match PathAndQuery::from_str(s) {
            Ok(target) if spoken && target.as_str() == s => Ok(Self(target)),
            Ok(_) | Err(InvalidUri { .. }) => Err(Refusal::Value { rule: Rule::Path, found: s.to_owned() }),
        }
    }
}

impl AsRef<str> for HttpPath {
    fn as_ref(&self) -> &str { self.0.as_str() }
}

impl PartialOrd for HttpPath {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) }
}

impl Ord for HttpPath {
    fn cmp(&self, other: &Self) -> Ordering { self.0.as_str().cmp(other.0.as_str()) }
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema)]
#[schemars(description = "Where an HTTP probe asks, written as a path with an optional port before it: `'/health'`, `':9100/metrics'`.")]
#[schemars(with = "String", rename = "Http")]
pub struct Http<P = Option<NonZero<u16>>> {
    pub port: P,
    pub path: HttpPath,
}

impl<P> FromStr for Http<P>
where P: Port
{
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let refused = || Refusal::Value { rule: P::RULE, found: s.to_owned() };
        let (head, path) = s.split_at(s.find('/').ok_or_else(refused)?);
        let port = match head.strip_prefix(':') {
            None if head.is_empty() => Ok(None),
            Some(digits)
                if digits.bytes().all(|byte| byte.is_ascii_digit())
                    && let Ok(port) = digits.parse() =>
                Ok(Some(port)),
            None | Some(_) => Err(refused()),
        }?;
        Ok(Self { port: P::stated(port).ok_or_else(refused)?, path: path.parse()? })
    }
}

impl<P> fmt::Display for Http<P>
where P: Port
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { port, path } = self;
        Into::<Option<NonZero<u16>>>::into(*port).iter().try_for_each(|port| write!(f, ":{port}"))?;
        write!(f, "{path}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase", bound = "Http<P>: Serialize")]
pub enum Probe<P = Option<NonZero<u16>>> {
    Http(Http<P>),
    Tcp(NonZero<u16>),
    Exec(NEVec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase", bound = "Probe<P>: Serialize")]
#[expect(unevaluated_default_field_value, reason = "The default names no type parameter, so every instance evaluates it alike")]
pub enum Ready<P = Option<NonZero<u16>>> {
    Notify,
    #[serde(untagged)]
    Probe {
        #[serde(flatten)]
        probe: Probe<P>,
        within: Duration = Ready::within(),
    },
}

impl Ready {
    #[must_use]
    pub const fn within() -> Duration { Duration::from_secs(const { NonZero::new(60).unwrap() }) }
}

impl<P> FromStr for Ready<P>
where P: Port
{
    type Err = serde_path_to_error::Error<serde_json::Error>;

    fn from_str(s: &str) -> Result<Self, Self::Err> { read(s.as_bytes()) }
}

impl<'de, P: Port> Deserialize<'de> for Ready<P> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> { ExternallyTagged::<Self>::deserialize_as(deserializer) }
}

impl JsonSchema for Ready {
    fn schema_name() -> Cow<'static, str> { "Ready".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut within = generator.subschema_for::<Duration>();
        within.insert("description".to_owned(), "How long a start may take to pass its probe: 60 seconds unless stated.".into());
        let probe = |key: &str, description: &str, mut asked: Schema, field: &str| {
            asked.insert("description".to_owned(), field.into());
            json_schema!({ "description": description, "type": "object", "properties": { key: asked, "within": within }, "additionalProperties": false, "required": [key] })
        };
        let (http, tcp) = (generator.subschema_for::<Http>(), generator.subschema_for::<NonZero<u16>>());
        let exec = json_schema!({ "type": "array", "items": { "type": "string" }, "minItems": 1 });
        json_schema!({
            "description": "When a started thing counts as ready: on the word of systemd's notify protocol, or once a probe answers.",
            "anyOf": [
                { "description": "The program tells systemd itself.", "type": "string", "const": "notify" },
                probe("http", "Ready once an HTTP request answers.", http, "Where the request goes."),
                probe("tcp", "Ready once a port accepts a connection.", tcp, "Port that accepts."),
                probe("exec", "Ready once a command exits with success.", exec, "Command that succeeds."),
            ],
        })
    }
}

impl<'de, P> Tagged<'de> for Ready<P>
where P: Port
{
    const EXPECTED: &'static str = "`notify`, or one probe of `http`, `tcp`, or `exec` beside an optional `within`";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: Error {
        (word == "notify").then_some(Self::Notify).ok_or_else(|| E::invalid_value(Unexpected::Str(word), &Self::EXPECTED))
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields, bound = "Http<P>: Deserialize<'de>")]
        struct Stated<P> {
            #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
            http: Option<Http<P>>,
            #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
            tcp: Option<NonZero<u16>>,
            #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
            exec: Option<DeserializeAsWrap<NEVec<String>, Text>>,
            #[serde(default = "Ready::within")]
            within: Duration,
        }
        let Stated { http, tcp, exec, within } = Stated::<P>::deserialize(MapAccessDeserializer::new(map))?;
        let probe = match (http, tcp, exec) {
            (Some(http), None, None) => Ok(Probe::Http(http)),
            (None, Some(tcp), None) => Ok(Probe::Tcp(tcp)),
            (None, None, Some(exec)) => Ok(Probe::Exec(exec.into_inner())),
            (_, _, _) => Err(A::Error::invalid_value(Unexpected::Map, &Self::EXPECTED)),
        }?;
        Ok(Self::Probe { probe, within })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "How a kept thing is stopped.")]
#[serde(default, deny_unknown_fields)]
pub struct Stop {
    #[schemars(description = "Signal sent first, where its supervisor sends `TERM` or the image's own if none is stated.")]
    pub signal: Option<Signal> = None,
    #[schemars(description = "How long it may take to exit before it is killed: 10 seconds unless stated.")]
    pub within: Duration = Self::within(),
}

impl Stop {
    #[must_use]
    pub const fn within() -> Duration { Duration::from_secs(const { NonZero::new(10).unwrap() }) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "How a daemon or a container is kept: when it starts and starts again, how many starts its supervisor tries, when it counts \
    as ready, and how it stops.")]
#[serde(default, deny_unknown_fields)]
#[serde(bound(deserialize = "S: Deserialize<'de>, R: Deserialize<'de>, Keep<S, R, P>: Default, Ready<P>: Deserialize<'de>", serialize = "S: Serialize, R: Serialize, Ready<P>: Serialize"))]
#[schemars(rename = "Keep", bound = "S: JsonSchema + Default, R: JsonSchema + Default, P: Default, Ready<P>: JsonSchema")]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Keep<S = Option<Start>, R = Option<Restart>, P = Option<NonZero<u16>>> {
    #[schemars(description = "When it starts: at login under user scope and at boot under system scope for a daemon, at boot for a stable or \
        expiring container, and at a stated act alone for an ephemeral one, unless stated.")]
    pub start: S,
    #[schemars(description = "Whether it starts again after it exits: on failure for a daemon, always for a stable or expiring container, and \
        never for an ephemeral one, unless stated.")]
    pub restart: R,
    #[schemars(description = "How many starts its supervisor tries: no limit unless stated.")]
    pub attempts: Attempts = Attempts::Unlimited,
    #[schemars(description = "When a started thing counts as ready, where none makes it ready once started.")]
    pub ready: Option<Ready<P>> = None,
    #[schemars(description = "How it is stopped.")]
    pub stop: Stop = Stop { .. },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema, strum::EnumDiscriminants)]
#[schemars(description = "When a container stops existing.")]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
#[strum_discriminants(derive(Deserialize, derive_more::Display), serde(rename_all = "lowercase"), display(rename_all = "lowercase"))]
pub enum Lifetime {
    #[schemars(description = "Removed when it stops, or when its session's last connection closes.")]
    #[schemars(transform = Role::Builder { name: "ephemeral", module: "zirbana", positional: vec![] })]
    Ephemeral,
    #[schemars(description = "Removed once a time passes, which a stated condition renews.")]
    #[schemars(transform = Role::Builder { name: "expiring", module: "zirbana", positional: vec!["time"] })]
    Expiring {
        #[schemars(description = "Time until it is removed.")]
        time: Duration,
        #[schemars(description = "What renews that time.")]
        renew: Option<Renew>,
    },
    #[schemars(description = "Removed by a stated act of a person alone.")]
    #[schemars(transform = Role::Builder { name: "stable", module: "zirbana", positional: vec![] })]
    #[default]
    Stable,
}
