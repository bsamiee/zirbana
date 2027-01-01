use core::fmt::Display;
use core::iter;
use core::str::FromStr;
use std::collections::BTreeSet;
use std::path::PathBuf;

use clap::error::ErrorKind;
use clap::{ArgAction, ArgGroup};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, Schema};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use serde_with::DeserializeFromStr;
use zirbana::decoding;
use zirbana::quantities::Duration;

use super::{Open, Operation, Project};
use crate::host::{DefinitionSource, Host, Run};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VALUES]

#[derive(Debug, Clone, Copy, Serialize, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "An RFC 3339 timestamp or Unix seconds")]
pub struct Moment(pub Timestamp);

impl FromStr for Moment {
    type Err = jiff::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> { text.parse::<i64>().map_or_else(|_| text.parse(), Timestamp::from_second).map(Self) }
}

#[derive(Debug, Clone, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", bound = "", description = "A name and its value as name=value")]
pub struct Assignment<Name, Value>(pub Name, pub Value);

impl<Name, Value> Assignment<Name, Value> {
    pub(super) fn into_pair(self) -> (Name, Value) { (self.0, self.1) }
}

impl<Name: FromStr<Err: Display>, Value: FromStr<Err: Display>> FromStr for Assignment<Name, Value> {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (name, value) = text.split_once('=').ok_or("expected a name, `=` and its value")?;
        Ok(Self(name.parse().map_err(|error: Name::Err| error.to_string())?, value.parse().map_err(|error: Value::Err| error.to_string())?))
    }
}

// --- [CALLS]

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Place {
    #[schemars(description = "Project folder, relative to the one this engine works in, or an absolute path")]
    pub directory: Option<PathBuf>,
    #[schemars(description = "Give up after this time. A session that already runs stays")]
    pub timeout: Option<Duration>,
    #[schemars(description = "Compiled definition to use in place of the folder's own, as `config` returns it. Its paths start in the folder, and `next` does not repeat it")]
    pub definition: Option<Map<String, Value>>,
}

impl Place {
    pub async fn open(self, run: Run, host: &Host, project: Project) -> Result<(Run, Host), DeploymentError> {
        let Self { directory, timeout, definition } = self;
        let stated = directory.map(|directory| host.root.join(directory));
        let folder = stated.clone().unwrap_or_else(|| host.root.clone());
        let directory = stated.or_else(|| run.directory.clone());
        let run = run.within(timeout).with_directory(directory);
        let definition = definition.map_or_else(|| host.definition.clone(), |document| DefinitionSource::Document(Value::Object(document).to_string().into_bytes().into()));
        let root = run.bounded(async || project.resolve(&folder, &definition).await).await?;
        Ok((run, Host { root, definition, ..host.clone() }))
    }
}

#[derive(Debug, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct Request<Input> {
    #[schemars(default, rename = "in", description = "Where the call works, and for how long")]
    pub place: Place,
    #[schemars(flatten)]
    pub input: Input,
}

impl<Input: clap::Args + DeserializeOwned + JsonSchema> Request<Input> {
    pub fn read(mut stated: Map<String, Value>) -> Result<Self, DeploymentError> {
        let place = stated.remove("in").map(|place| decode(&place)).transpose()?.unwrap_or_default();
        let schema = SchemaSettings::draft2020_12().into_generator().into_root_schema_for::<Input>();
        let properties = || schema.get("properties").and_then(Value::as_object).into_iter().flatten();
        let known = properties().map(|(name, _)| name).collect_vec();
        stated.keys().find(|name| !known.contains(name)).map_or(Ok(()), |unknown| {
            let known = iter::chain(known.iter().map(|name| name.as_str()), ["in"]).format_with(", ", |name, out| out(&format_args!("`{name}`")));
            Err(DeploymentError::refused(unknown, format!("no argument has this name. The operation takes {known}")))
        })?;
        properties().filter_map(|(name, property)| Some((name, property.get("default")?))).for_each(|(name, default)| _ = stated.entry(name.as_str()).or_insert_with(|| default.clone()));
        Ok(Self { place, input: decode(&stated)? })
    }
}

impl<O: Operation> Request<O> {
    pub async fn open(self, run: Run, host: &Host) -> Result<Call<O>, DeploymentError> {
        let Self { place, input } = self;
        let (run, host) = place.open(run, host, input.on().project()).await?;
        Ok(Call { run, host, input })
    }
}

impl<Input> From<Input> for Request<Input> {
    fn from(input: Input) -> Self { Self { place: Place::default(), input } }
}

#[derive(Debug)]
pub struct Call<Input> {
    pub mut(super) run: Run,
    pub mut(super) host: Host,
    pub mut(super) input: Input,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! choice {
    ($choice:ident { $($case:ident { $($(#[$($rule:tt)+])* $argument:ident: $type:ty),* $(,)? } => $value:expr),+ $(,)? }) => {
        const _: () = {
            $(
                #[derive(clap::Args)]
                #[group(skip)]
                struct $case { $($(#[$($rule)+])* $argument: $type,)* }
            )+

            const CASES: &[&str] = &[$(concat!(stringify!($choice), ".", stringify!($case))),+];

            impl clap::Args for $choice {
                fn augment_args(command: clap::Command) -> clap::Command {
                    $crate::requests::exclusive(command, CASES, &[$(<$case as clap::Args>::augment_args_for_update),+])
                }

                fn augment_args_for_update(command: clap::Command) -> clap::Command { Self::augment_args(command) }
            }

            impl clap::FromArgMatches for $choice {
                fn from_arg_matches(matches: &clap::ArgMatches) -> Result<Self, clap::Error> {
                    let cases: [fn(&clap::ArgMatches) -> Result<Self, clap::Error>; _] = [$(|matches| {
                        let $case { $($argument),* } = clap::FromArgMatches::from_arg_matches(matches)?;
                        $(_ = &$argument;)*
                        Ok($value)
                    }),+];
                    let [.., last] = cases;
                    core::iter::zip(CASES, cases).find(|(case, _)| matches.contains_id(case)).map_or(last, |(_, stated)| stated)(matches)
                }

                fn update_from_arg_matches(&mut self, matches: &clap::ArgMatches) -> Result<(), clap::Error> { Self::from_arg_matches(matches).map(|chosen| *self = chosen) }
            }
        };
    };
}

pub(crate) fn exclusive(command: clap::Command, cases: &'static [&'static str], words: &[fn(clap::Command) -> clap::Command]) -> clap::Command {
    iter::zip(cases, words).fold(command, |command, (case, words)| {
        let own = words(clap::Command::default());
        let group = ArgGroup::new(case).args(own.get_arguments().map(clap::Arg::get_id)).multiple(true);
        words(command).group(group.conflicts_with_all(cases.iter().filter(|other| *other != case)))
    })
}

pub(crate) fn describe<Input: clap::Args>(schema: &mut Schema) {
    let command = Input::augment_args(clap::Command::default());
    let properties = schema.get_mut("properties").and_then(Value::as_object_mut).into_iter().flatten();
    let optional = properties.filter_map(|(name, property)| {
        let property = property.as_object_mut()?;
        let argument = command.get_arguments().find(|argument| argument.get_id().as_str().replace('_', "").eq_ignore_ascii_case(name));
        let help = argument.map_or_else(|| alternatives(&command, property), |argument| argument.get_help().map(ToString::to_string));
        help.into_iter().for_each(|help| _ = property.entry("description").or_insert_with(|| help.into()));
        argument.and_then(default_value).into_iter().for_each(|value| _ = property.entry("default").or_insert(value));
        property.contains_key("default").then(|| name.clone())
    });
    let optional = optional.collect::<BTreeSet<_>>();
    let required = schema.get_mut("required").and_then(Value::as_array_mut);
    required.into_iter().for_each(|required| required.retain(|name| name.as_str().is_none_or(|name| !optional.contains(name))));
}

fn decode<T: DeserializeOwned>(value: &impl Serialize) -> Result<T, DeploymentError> {
    decoding::read(&serde_json::to_vec(value)?).map_err(|source| DeploymentError::reported(FailureClass::Refused, source).during("decode the operation arguments"))
}

fn alternatives(command: &clap::Command, property: &Map<String, Value>) -> Option<String> {
    let choice = property.get("$ref")?.as_str()?.rsplit('/').next()?;
    let cases = command.get_groups().filter(|group| group.get_id().as_str().split('.').next() == Some(choice));
    let words = cases.flat_map(|case| case.get_args().filter_map(move |id| command.get_arguments().find(|argument| argument.get_id() == id)));
    Some(words.filter_map(|word| Some(format!("`{}`: {}", word.get_id(), word.get_help()?))).join(". ")).filter(|help| !help.is_empty())
}

fn default_value(argument: &clap::Arg) -> Option<Value> {
    match (argument.get_action(), argument.get_default_values()) {
        _ if argument.is_required_set() => None,
        (ArgAction::SetTrue, _) => Some(Value::Bool(false)),
        (ArgAction::Append, _) => Some(Value::Array(Vec::new())),
        (_, [value]) => value.to_str().map(|text| decoding::read(text.as_bytes()).unwrap_or_else(|_| text.into())),
        _ => None,
    }
}

impl From<DeploymentError> for clap::Error {
    fn from(refused: DeploymentError) -> Self { Self::raw(ErrorKind::ValueValidation, format_args!("{refused}\n")) }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use choice;
