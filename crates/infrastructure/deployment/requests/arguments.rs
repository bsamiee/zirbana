use core::fmt::Display;
use core::str::FromStr;
use core::{iter, slice};
use std::path::{Path, PathBuf};

use clap::builder::{Str, ValueParser};
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{ArgAction, Id};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::generate::SchemaSettings;
use schemars::transform::{RecursiveTransform, Transform};
use schemars::{JsonSchema, Schema};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use serde_with::DeserializeFromStr;
use zirbana::decoding;
use zirbana::quantities::Duration;

use super::Open;
use crate::host::{DefinitionSource, Host, Run};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLACES]

#[diagnostic::on_unimplemented(
    message = "`{Self}` does not say where it works",
    note = "declare the request with `#[request(environment)]`, `#[request(target)]`, `#[request(review)]`, `#[request(Target::Local)]` or `#[request(Project::Required)]`"
)]
pub trait Arguments: clap::Args + DeserializeOwned + JsonSchema + 'static {
    type On: Open;

    fn on(&self) -> Self::On;
}

macro_rules! request {
    attr() { $($item:tt)+ } => {
        #[derive(Debug, serde::Deserialize, schemars::JsonSchema, clap::Args)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        $($item)+
    };
    attr($place:ident::$chosen:ident) { $(#[$($attr:tt)+])* $seen:vis struct $name:ident $fields:tt } => {
        #[$crate::requests::request]
        $(#[$($attr)+])* $seen struct $name $fields

        impl $crate::requests::Arguments for $name {
            type On = $crate::requests::$place;

            fn on(&self) -> Self::On { $crate::requests::$place::$chosen }
        }
    };
    attr(subject, $place:ident) {
        $(#[$($attr:tt)+])*
        $seen:vis struct $name:ident $(<const $variant:ident: $kind:ty>)? { $(#[$($rule:tt)+])* $subject_seen:vis $subject:ident: $type:ty, $($fields:tt)* }
    } => {
        $crate::requests::request! { @$place, "The environment, such as production"; { $(#[$($rule)+])* $subject_seen $subject: $type, }
            $(#[$($attr)+])* $seen struct $name $(<const $variant: $kind>)? { $($fields)* }
        }
    };
    attr($place:ident) { $($item:tt)+ } => { $crate::requests::request! { @$place, "The environment, such as production"; {} $($item)+ } };
    attr($place:ident, $help:literal) { $($item:tt)+ } => { $crate::requests::request! { @$place, $help; {} $($item)+ } };
    (@environment, $help:literal; $($item:tt)+) => {
        $crate::requests::request! { @on ::zirbana::names::Name, { #[arg(help = $help)] environment: ::zirbana::names::Name } $($item)+ }
    };
    (@target, $help:literal; $($item:tt)+) => {
        $crate::requests::request! { @on $crate::requests::Target, {
            #[arg(default_value = ::zirbana::reference::LOCAL, help = $help)] #[serde(default)] environment: $crate::requests::Target
        } $($item)+ }
    };
    (@review, $help:literal; $($item:tt)+) => {
        $crate::requests::request! { @on (::zirbana::names::Name, $crate::requests::releases::Review), {
            #[arg(help = $help)] environment: ::zirbana::names::Name,
            #[command(flatten)] #[serde(flatten)] review: $crate::requests::releases::Review
        } $($item)+ }
    };
    (@on $place:ty, { $($(#[$($rule:tt)+])* $field:ident: $type:ty),+ } { $($subject:tt)* }
        $(#[$($attr:tt)+])* $seen:vis struct $name:ident $(<const $variant:ident: $kind:ty>)? { $($fields:tt)* }
    ) => {
        #[$crate::requests::request]
        $(#[$($attr)+])*
        $seen struct $name $(<const $variant: $kind>)? { $($subject)* $($(#[$($rule)+])* pub $field: $type,)+ $($fields)* }

        impl $(<const $variant: $kind>)? $crate::requests::Arguments for $name $(<$variant>)? {
            type On = $place;

            fn on(&self) -> Self::On { ($(self.$field.clone()),+) }
        }
    };
}

macro_rules! decoded {
    ($arguments:ident => $value:ident) => {
        impl clap::Args for $value {
            fn augment_args(command: clap::Command) -> clap::Command { <$arguments as clap::Args>::augment_args(command) }

            fn augment_args_for_update(command: clap::Command) -> clap::Command { <$arguments as clap::Args>::augment_args_for_update(command) }
        }

        impl clap::FromArgMatches for $value {
            fn from_arg_matches(matches: &clap::ArgMatches) -> Result<Self, clap::Error> {
                let arguments = <$arguments as clap::FromArgMatches>::from_arg_matches(matches)?;
                Self::try_from(arguments).map_err(|refused| clap::Error::raw(clap::error::ErrorKind::ValueValidation, format!("{refused}\n")))
            }

            fn update_from_arg_matches(&mut self, matches: &clap::ArgMatches) -> Result<(), clap::Error> { Self::from_arg_matches(matches).map(|value| *self = value) }
        }
    };
}

pub(crate) use {decoded, request};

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
        let known = schema.get("properties").and_then(Value::as_object).into_iter().flat_map(Map::keys).collect_vec();
        stated.keys().find(|name| !known.contains(name)).map_or(Ok(()), |unknown| {
            let known = iter::chain(known.iter().map(|name| name.as_str()), ["in"]).format_with(", ", |name, out| out(&format_args!("`{name}`")));
            Err(DeploymentError::Destination { name: unknown.clone(), reason: format!("no argument has this name. The operation takes {known}") })
        })?;
        let input = decode(&stated)?;
        ruled(&Input::augment_args(clap::Command::default()), &known, &stated)?;
        Ok(Self { place, input })
    }

    pub fn describe(schema: &mut Schema) {
        let command = Input::augment_args(clap::Command::default());
        RecursiveTransform(|level: &mut Schema| describe(&command, level)).transform(schema);
    }
}

impl<Input: Arguments> Request<Input> {
    pub async fn open(self, run: Run, host: &Host) -> Result<Call<Input>, DeploymentError> {
        let Self { place: Place { directory, timeout, definition }, input } = self;
        let stated = directory.map(|directory| host.root.join(directory));
        let folder = stated.clone().unwrap_or_else(|| host.root.clone());
        let directory = stated.or_else(|| run.directory().map(Path::to_owned));
        let run = run.within(timeout).with_directory(directory);
        let definition = definition.map_or_else(|| host.definition.clone(), |document| DefinitionSource::Document(Value::Object(document).to_string().into_bytes().into()));
        let root = run.bounded(async || input.on().project().resolve(&folder, &definition).await).await?;
        Ok(Call { run, host: Host { root, definition, ..host.clone() }, input })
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

fn decode<T: DeserializeOwned>(value: &impl Serialize) -> Result<T, DeploymentError> {
    decoding::read(&serde_json::to_vec(value)?).map_err(|source| DeploymentError::foreign(FailureClass::Refused, source).during("decode the operation arguments"))
}

fn argument<'command>(command: &'command clap::Command, name: &str) -> Option<&'command clap::Arg> { command.get_arguments().find(|argument| is_same(name, argument.get_id().as_str())) }

fn is_same(property: &str, id: &str) -> bool {
    let plain = |name: &str| name.replace('_', "").to_ascii_lowercase();
    plain(property) == plain(id)
}

// --- [RULES]

fn ruled(command: &clap::Command, known: &[&String], stated: &Map<String, Value>) -> Result<(), DeploymentError> {
    let given = arguments(command, stated);
    let flags = command.clone().no_binary_name(true).subcommand_required(false).arg_required_else_help(false).mut_args(|argument| {
        let name = Str::from(argument.get_id().clone());
        argument.long(name).action(ArgAction::Set).num_args(1).value_parser(ValueParser::string()).last(false).required(false)
    });
    let judged = |ids: &[&str]| flags.clone().try_get_matches_from(ids.iter().map(|id| format!("--{id}=1"))).err();
    let Some(broken) = judged(&given.iter().map(|(id, _)| id.as_str()).collect_vec()) else { return Ok(()) };
    let written = |id: &str| {
        let stated = given.iter().find(|(argument, _)| argument.as_str() == id).map(|(_, name)| name.as_str());
        stated.or_else(|| known.iter().find(|name| is_same(name, id)).map(|name| name.as_str()))
    };
    let named = |ids: &[&str]| ids.iter().map(|&id| written(id).unwrap_or(id)).join("`, `");
    let blamed = blamed_by(&broken, ContextKind::InvalidArg);
    let is_lacking = |ids: &[&str]| judged(ids).is_some_and(|broken| blamed.iter().all(|id| blamed_by(&broken, ContextKind::InvalidArg).contains(id)));
    let reason = match broken.kind() {
        ErrorKind::ArgumentConflict => format!("excludes `{}`. State one of them", named(&blamed_by(&broken, ContextKind::PriorArg))),
        _ => {
            let others = flags.get_arguments().map(|argument| argument.get_id().as_str()).filter(|id| !blamed.contains(id) && written(id).is_some());
            match others.filter(|&id| is_lacking(&[]) && !is_lacking(&[id])).collect_vec().as_slice() {
                [] => "another argument needs this stated too".to_owned(),
                instead => format!("state this, or `{}` in its place", named(instead)),
            }
        }
    };
    Err(DeploymentError::Destination { name: named(&blamed), reason })
}

fn blamed_by(broken: &clap::Error, kind: ContextKind) -> Vec<&str> {
    let texts = match broken.get(kind) {
        Some(ContextValue::String(text)) => slice::from_ref(text),
        Some(ContextValue::Strings(texts)) => texts.as_slice(),
        _ => &[],
    };
    texts.iter().filter_map(|text| text.trim_start_matches('-').split(' ').next()).collect()
}

fn arguments<'command>(command: &'command clap::Command, stated: &Map<String, Value>) -> Vec<(&'command Id, String)> {
    let held = stated.iter().filter(|(_, value)| !matches!(value, Value::Null | Value::Bool(false)) && value.as_array().is_none_or(|items| !items.is_empty()));
    held.flat_map(|(name, value)| match (argument(command, name), value.as_object()) {
        (Some(argument), _) => vec![(argument.get_id(), name.clone())],
        (None, Some(group)) if !group.keys().any(|inner| command.find_subcommand(inner).is_some()) =>
            arguments(command, group).into_iter().map(|(id, inner)| (id, format!("{name}.{inner}"))).collect(),
        (None, _) => Vec::new(),
    })
    .collect()
}

// --- [DESCRIPTIONS]

fn describe(command: &clap::Command, schema: &mut Schema) {
    let properties = schema.get_mut("properties").and_then(Value::as_object_mut);
    properties.into_iter().flatten().filter_map(|(name, property)| Some((name, <&mut Schema>::try_from(property).ok()?))).for_each(|(name, property)| {
        match command.find_subcommand(name).filter(|_| property.get("properties").is_some()) {
            Some(subcommand) => describe(subcommand, property),
            None => {
                let help = argument(command, name).and_then(clap::Arg::get_help);
                help.into_iter().for_each(|help| _ = property.ensure_object().entry("description").or_insert_with(|| help.to_string().into()));
            }
        }
    });
}
