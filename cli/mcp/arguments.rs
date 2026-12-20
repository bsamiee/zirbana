use core::any::TypeId;
use core::num::NonZero;
use core::time::Duration;
use std::ffi::OsString;

use clap::{Arg, ArgAction, Command};
use rmcp::ErrorData;
use rmcp::model::{JsonObject, Tool, ToolAnnotations};
use serde_json::{Value, json};

use super::process::Execution;

#[derive(Debug)]
pub(super) struct Operation {
    pub(super) tool: Tool,
    command: Command,
    path: Vec<String>,
    stdin: bool,
    structured: bool,
}

pub(super) struct Invocation {
    pub(super) argv: Vec<OsString>,
    pub(super) input: Option<String>,
    pub(super) within: Option<Duration>,
    pub(super) structured: bool,
}

impl Operation {
    pub(super) fn catalog(mut root: Command) -> impl Iterator<Item = Self> {
        root.build();
        root.get_subcommands().filter(|command| visible_command(command) && command.get_name() != "mcp")
            .flat_map(|command| Self::leaves(command, Vec::new())).collect::<Vec<_>>().into_iter()
    }

    fn leaves(command: &Command, mut path: Vec<String>) -> Vec<Self> {
        path.push(command.get_name().to_owned());
        let children = command.get_subcommands().filter(|child| visible_command(child)).collect::<Vec<_>>();
        match children.as_slice() {
            [] => vec![Self::leaf(command, path)],
            children => children.iter().flat_map(|child| Self::leaves(child, path.clone())).collect(),
        }
    }

    fn leaf(command: &Command, path: Vec<String>) -> Self {
        let name = path.join("-");
        let stdin = matches!(name.as_str(), "connect" | "exec" | "session-attach");
        let properties = visible(command).map(|arg| (arg.get_id().to_string(), schema(arg)))
            .chain(stdin.then(|| ("stdin".to_owned(), json!({"type":"string","description":"Pass this text before closing the command’s input"}))))
            .chain([("within".to_owned(), json!({"type":"string","description":"Interrupt the command after this duration"}))]).collect::<JsonObject>();
        let required = visible(command).filter(|arg| arg.is_required_set()).map(Arg::get_id).map(ToString::to_string).collect::<Vec<_>>();
        let schema = JsonObject::from_iter([
            ("type".to_owned(), json!("object")),
            ("properties".to_owned(), Value::Object(properties)),
            ("required".to_owned(), json!(required)),
            ("additionalProperties".to_owned(), json!(false)),
        ]);
        let tool = Tool::new_with_raw(name.clone(), command.get_about().map(|help| help.to_string().into()), schema).with_output_schema::<Execution>()
            .with_annotations(ToolAnnotations::new().read_only(matches!(name.as_str(), "logs" | "plan")));
        Self { tool, command: command.clone(), path, stdin, structured: matches!(name.as_str(), "emit" | "session-attach") }
    }

    pub(super) fn invocation(&self, mut supplied: JsonObject) -> Result<Invocation, ErrorData> {
        let stdin = self.stdin.then(|| supplied.remove("stdin")).flatten().map(|input| text(input, "stdin")).transpose()?;
        let within = supplied.remove("within").map(|value| crate::invocation::waited(&text(value, "within")?).map_err(|error| invalid("within", error))).transpose()?;
        let mut argv = self.path.iter().map(OsString::from).collect::<Vec<_>>();
        let mut positionals = Vec::new();
        let mut structured = self.structured;
        for arg in visible(&self.command) {
            let id = arg.get_id().as_str();
            let value = supplied.remove(id).or_else(|| (arg.get_long() == Some("json")).then_some(json!(true)));
            structured |= arg.get_long() == Some("json") && value == Some(Value::Bool(true));
            match arg.get_index() {
                Some(index) => positionals.push((index, arg, value)),
                None => {
                    let encoded = value.map(|value| option(arg, value)).transpose()?;
                    argv.extend(encoded.into_iter().flatten());
                }
            }
        }
        supplied.keys().next().map_or(Ok(()), |name| Err(invalid(name, "is not an argument of this tool")))?;
        positionals.sort_by_key(|(index, ..)| *index);
        let last = positionals.iter().rposition(|(_, _, value)| value.is_some());
        let positionals = &mut positionals[..last.map_or(0, |index| index + 1)];
        argv.extend((!positionals.is_empty() && !positionals.iter().any(|(_, arg, _)| arg.is_last_set())).then(|| OsString::from("--")));
        for (_, arg, value) in positionals {
            argv.extend(arg.is_last_set().then(|| OsString::from("--")));
            match value.take() {
                Some(value) => argv.extend(values(arg, value)?),
                None => match arg.get_default_values() {
                    [] => return Err(invalid(arg.get_id().as_str(), "is required before later positional arguments")),
                    defaults => argv.extend(defaults.iter().cloned().map(OsString::from)),
                },
            }
        }
        Ok(Invocation { argv, input: stdin, within, structured })
    }
}

fn visible_command(command: &Command) -> bool { !command.is_hide_set() && command.get_name() != "help" }

fn visible(command: &Command) -> impl Iterator<Item = &Arg> {
    command.get_arguments().filter(|arg| !arg.is_hide_set() && matches!(arg.get_action(), ArgAction::Set | ArgAction::Append | ArgAction::Count | ArgAction::SetTrue | ArgAction::SetFalse))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::IntoStaticStr)]
#[strum(serialize_all = "lowercase")]
enum Kind {
    Boolean,
    Integer,
    Number,
    String,
}

fn kind(arg: &Arg) -> Kind {
    let ty = arg.get_value_parser().type_id();
    match arg.get_action() {
        ArgAction::SetTrue | ArgAction::SetFalse => Kind::Boolean,
        ArgAction::Count => Kind::Integer,
        _ if [TypeId::of::<f32>(), TypeId::of::<f64>()].into_iter().any(|expected| ty == expected) => Kind::Number,
        _ if [
            TypeId::of::<i32>(), TypeId::of::<i64>(), TypeId::of::<u16>(), TypeId::of::<u32>(), TypeId::of::<u64>(), TypeId::of::<usize>(),
            TypeId::of::<NonZero<u16>>(), TypeId::of::<NonZero<u32>>(), TypeId::of::<NonZero<u64>>(), TypeId::of::<NonZero<usize>>(), TypeId::of::<reqwest::StatusCode>(),
        ].into_iter().any(|expected| ty == expected) => Kind::Integer,
        _ => Kind::String,
    }
}

fn many(arg: &Arg) -> bool { matches!(arg.get_action(), ArgAction::Append) || arg.get_num_args().is_some_and(|arity| arity.max_values() > 1) }

fn bare(arg: &Arg) -> bool { !arg.is_positional() && arg.get_action().takes_values() && arg.get_num_args().is_some_and(|arity| arity.min_values() == 0) }

fn schema(arg: &Arg) -> Value {
    let kind = kind(arg);
    let choices = arg.get_possible_values().into_iter().filter(|value| !value.is_hide_set()).map(|value| json!(value.get_name())).collect::<Vec<_>>();
    let item = JsonObject::from_iter([("type".to_owned(), json!(<&str>::from(kind)))].into_iter().chain((!choices.is_empty()).then_some(("enum".to_owned(), json!(choices)))));
    let mut fields = match (many(arg), bare(arg)) {
        (true, _) => JsonObject::from_iter([("type".to_owned(), json!("array")), ("items".to_owned(), Value::Object(item))]),
        (false, true) => JsonObject::from_iter([("anyOf".to_owned(), json!([item, {"type":"null"}]))]),
        (false, false) => item,
    };
    fields.extend(arg.get_help().map(|help| ("description".to_owned(), json!(help.to_string()))));
    let default = match (arg.get_default_values(), many(arg)) {
        ([_], false) if arg.get_long() == Some("json") => Some(json!(true)),
        ([value], false) if kind == Kind::String => value.to_str().map(|value| json!(value)),
        ([value], false) => value.to_str().and_then(|value| serde_json::from_str(value).ok()),
        _ => None,
    };
    fields.extend(default.map(|value| ("default".to_owned(), value)));
    Value::Object(fields)
}

fn values(arg: &Arg, value: Value) -> Result<Vec<OsString>, ErrorData> {
    let name = arg.get_id().as_str();
    let kind = kind(arg);
    let scalar = |value| match (kind, value) {
        (Kind::String, Value::String(text)) => Ok(OsString::from(text)),
        (Kind::Number, Value::Number(number)) => Ok(OsString::from(number.to_string())),
        (Kind::Integer, Value::Number(number)) if number.is_i64() || number.is_u64() => Ok(OsString::from(number.to_string())),
        (Kind::Integer, Value::Number(number)) => number.as_f64().filter(|number| number.fract() == 0.0)
            .map(|number| OsString::from(format!("{number:.0}"))).ok_or_else(|| invalid(name, "expects an integer")),
        _ => Err(invalid(name, format_args!("expects a {}", <&str>::from(kind)))),
    };
    match (many(arg), value) {
        (true, Value::Array(items)) => items.into_iter().map(scalar).collect(),
        (true, _) => Err(invalid(name, "expects an array")),
        (false, value) => scalar(value).map(|value| vec![value]),
    }
}

fn option(arg: &Arg, value: Value) -> Result<Vec<OsString>, ErrorData> {
    let name = arg.get_id().as_str();
    let flag = arg.get_long().map(|long| format!("--{long}")).or_else(|| arg.get_short().map(|short| format!("-{short}"))).ok_or_else(|| invalid(name, "has no option spelling"))?;
    let bind = |value: OsString| {
        let mut option = OsString::from(&flag);
        option.push("=");
        option.push(value);
        option
    };
    match (arg.get_action(), value) {
        (ArgAction::SetTrue | ArgAction::SetFalse, Value::Bool(value)) => Ok((value == matches!(arg.get_action(), ArgAction::SetTrue)).then(|| OsString::from(&flag)).into_iter().collect()),
        (ArgAction::Count, Value::Number(count)) => count.as_u64().and_then(|count| u8::try_from(count).ok())
            .map(|count| core::iter::repeat_n(OsString::from(&flag), usize::from(count)).collect()).ok_or_else(|| invalid(name, "expects an option count")),
        (_, Value::Null) if bare(arg) => Ok(vec![flag.into()]),
        (ArgAction::Append, value) => Ok(values(arg, value)?.into_iter().map(bind).collect()),
        (_, value) => {
            let mut values = values(arg, value)?.into_iter();
            Ok(values.next().map(bind).into_iter().chain(values).collect())
        }
    }
}

fn text(value: Value, name: &str) -> Result<String, ErrorData> {
    match value {
        Value::String(text) => Ok(text),
        _ => Err(invalid(name, "expects a string")),
    }
}

fn invalid(argument: &str, issue: impl core::fmt::Display) -> ErrorData { ErrorData::invalid_params(format!("{argument} {issue}"), Some(json!({"argument":argument}))) }
