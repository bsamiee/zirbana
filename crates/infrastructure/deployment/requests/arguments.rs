use core::{iter, slice};
use std::path::PathBuf;

use clap::builder::{Str, ValueParser};
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{ArgAction, Id};
use itertools::Itertools;
use schemars::generate::SchemaSettings;
use schemars::transform::{RecursiveTransform, Transform};
use schemars::{JsonSchema, Schema};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zirbana::decoding;
use zirbana::quantities::Duration;

use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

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
        let place = stated.remove("in").map(|place| decoded(&place)).transpose()?.unwrap_or_default();
        let schema = SchemaSettings::draft2020_12().into_generator().into_root_schema_for::<Input>();
        let known = schema.get("properties").and_then(Value::as_object).into_iter().flat_map(Map::keys).collect_vec();
        stated.keys().find(|name| !known.contains(name)).map_or(Ok(()), |unknown| {
            let known = iter::chain(known.iter().map(|name| name.as_str()), ["in"]).format_with(", ", |name, out| out(&format_args!("`{name}`")));
            Err(DeploymentError::Destination { name: unknown.clone(), reason: format!("no argument has this name. The operation takes {known}") })
        })?;
        let input = decoded(&stated)?;
        ruled(&Input::augment_args(clap::Command::default()), &known, &stated)?;
        Ok(Self { place, input })
    }

    pub fn describe(schema: &mut Schema) {
        let command = Input::augment_args(clap::Command::default());
        RecursiveTransform(|level: &mut Schema| describe(&command, level)).transform(schema);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decoded<T: DeserializeOwned>(value: &impl Serialize) -> Result<T, DeploymentError> {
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
