use core::iter;
use std::collections::HashSet;

use genco::lang::csharp;
use genco::quote;
use genco::tokens::quoted;
use heck::AsUpperCamelCase;
use itertools::Itertools;
use serde_json::Value;
use zirbana::app::App;
use zirbana::resource::connection::{Interface, Property};
use zirbana::resource::postgres::Setting;

use crate::location::Library;
use crate::messages::{Body, Definition, Type, distinct};
use crate::variables::{Entry, LIBRARY, Record, Scalar, Typed, Variables, WHOLE, formatted, passage};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn declaration(record: &Record) -> csharp::Tokens {
    let Record { interface, properties } = record;
    let name = &format!("{interface}Connection");
    let roles = match (record.is_whole(), interface) {
        (true, Interface::Queue) => " : IJobSender, IJobReceiver",
        (true, Interface::QueueSender | Interface::Stream) => " : IJobSender",
        (true, Interface::QueueReceiver) => " : IJobReceiver",
        _ => "",
    };
    let fields = &record.fields().map(|(property, encoding, doc)| (AsUpperCamelCase(property.to_string()).to_string(), property, encoding, doc)).collect_vec();
    let is_postgres = properties.contains(&Property::PoolUrl);
    let urls = fields.iter().filter(|_| is_postgres).filter_map(|(parameter, property, ..)| Some((parameter, parameter.strip_suffix("Url")?, *property == Property::PoolUrl)));
    quote! {
        $(format!("/// <summary>{}</summary>", interface.description()))
        $(for (parameter, .., doc) in fields => $(doc.map(|doc| format!(r#"/// <param name="{parameter}">{doc}</param>"#)))$['\r'])
        public sealed record $name(
            $(for (parameter, _, encoding, _) in fields join (,$['\r']) => $(Scalar::from(*encoding).csharp) $parameter))$roles
        {
            $(for (parameter, route, is_pooled) in urls =>
                public Secret $(route)ConnectionString => PostgresKeywords.$(if is_pooled { Pooled } else { Direct })($parameter, Tls);
                $['\n']
            )
            public static $name Read(Variables variables, string name) => new(
                $(for (_, property, encoding, _) in fields join (,$['\r']) => variables.$(encoding.to_string())($$$(quoted(format!("{{name}}_{property}"))))));
        }
    }
}

fn annotated(typed: &Type<'_>) -> String {
    let sole = |names: Vec<String>| names.into_iter().unique().exactly_one().unwrap_or_else(|_| "JsonElement".to_owned());
    match typed {
        Type::Scalar(encoding) => Scalar::from(*encoding).csharp.to_owned(),
        Type::Number => "double".to_owned(),
        Type::Null => "JsonElement?".to_owned(),
        Type::Constant(values) => {
            let kinds = values.iter().map(|value| match value {
                Setting::Text(_) => "string",
                Setting::Integer(_) => "long",
                Setting::Boolean(_) => "bool",
            });
            sole(kinds.map(ToOwned::to_owned).collect())
        }
        Type::List(item) => format!("IReadOnlyList<{}>", annotated(item)),
        Type::Union(members) => {
            let (nulls, stated): (Vec<_>, Vec<_>) = members.iter().partition(|member| matches!(member, Type::Null));
            let held = sole(stated.into_iter().map(annotated).collect());
            if nulls.is_empty() { held } else { optional(held) }
        }
        Type::Record(name) => name.clone(),
        Type::Alias { target, .. } => annotated(target),
    }
}

fn optional(typed: String) -> String { if typed.ends_with('?') { typed } else { format!("{typed}?") } }

fn definition(Definition { name, description, body }: &Definition<'_>) -> Option<csharp::Tokens> {
    const MEMBERS: [&str; 10] = ["Clone", "EqualityContract", "Equals", "Finalize", "GetHashCode", "GetType", "MemberwiseClone", "PrintMembers", "ReferenceEquals", "ToString"];
    let Body::Record(fields) = body else { return None };
    let summary = |text: &Option<String>| text.as_ref().map(|text| format!("/// <summary>{}</summary>", text.replace('&', "&amp;").replace('<', "&lt;")));
    let mut taken = MEMBERS.into_iter().chain([name.as_str()]).map(ToOwned::to_owned).collect::<HashSet<_>>();
    let properties = fields.iter().map(|field| {
        let property = AsUpperCamelCase(field.key).to_string();
        let property = if property.starts_with(char::is_alphabetic) { property } else { format!("_{property}") };
        (distinct(&mut taken, &property), field)
    });
    let properties = &properties.collect_vec();
    Some(quote! {
        $(summary(description))
        public sealed record $name
        {
            $(for (property, field) in properties join ($['\n']) =>
                $(summary(&field.description))
                [JsonPropertyName($(Value::from(field.key).to_string()))$(if !field.is_required { , JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull) })]
                public $(if field.is_required { required $(annotated(&field.typed)) } else { $(optional(annotated(&field.typed))) }) $property { get; init; }
            )
        }
    })
}

fn file(heading: &str, body: csharp::Tokens) -> String {
    let tokens: csharp::Tokens = quote! {
        $("// <auto-generated/>")
        $(format!("// {heading}"))
        $("#nullable enable")
        $("#pragma warning disable CS1573, CS1591")
        $['\n']
        $body
    };
    formatted(&tokens)
}

#[must_use]
pub fn library() -> String {
    let body = quote! {
        namespace Zirbana;
        $['\n']
        $(for record in Record::every() join ($['\n']) => $(declaration(&record)))
    };
    file(LIBRARY, body)
}

pub(crate) fn render(app: &App, library: Library) -> String {
    let variables = Variables::new(app, |key| AsUpperCamelCase(key).to_string());
    let (_, records) = variables.shared_and_own(library);
    let (imports, reading): (Vec<_>, Vec<_>) = match library {
        Library::Referenced if variables.definitions.is_empty() => (vec!["using System;"], Vec::new()),
        Library::Referenced => (vec!["using System;", "using System.Collections.Generic;", "using System.Text.Json;", "using System.Text.Json.Serialization;"], Vec::new()),
        Library::Embedded => include_str!("csharp/Reading.cs").lines().filter(|line| !line.starts_with("namespace ")).partition(|line| line.starts_with("using ")),
    };
    let held = |entry: &Entry<'_>| match (entry.typed, &entry.message, library) {
        (Typed::Record(interface), Some(message), Library::Referenced) => format!("{interface}Connection<{}>", annotated(message)),
        (Typed::Record(interface), ..) => format!("{interface}Connection"),
        (Typed::Value(encoding), ..) => Scalar::from(encoding).csharp.to_owned(),
    };
    let read = |entry: &Entry<'_>| match entry.typed {
        Typed::Record(_) => format!("{}.Read", held(entry)),
        Typed::Value(encoding) => format!("static (variables, name) => variables.{encoding}(name)"),
    };
    let messages = variables.definitions.iter().filter(|_| library == Library::Referenced).filter_map(definition);
    let body: csharp::Tokens = quote! {
        namespace Zirbana.$(AsUpperCamelCase(variables.app).to_string())App;
        $['\n']
        $(passage(imports))
        $['\n']
        $(for record in records => $(declaration(record))$['\n'])
        $(for message in messages => $message$['\n'])
        $(format!("/// <summary>{}</summary>", variables.description()))
        public sealed record ResourceValues(
            $(for entry in &variables.entries join (,$['\r']) => $(held(entry)) $(&entry.name)));
        $['\n']
        public static class Resources
        {
            $(for entry in &variables.entries =>
                public static readonly Resource<$(held(entry))> $(&entry.name) =
                    new($(quoted(variables.app)), $(quoted(entry.variable.as_ref())), $(read(entry))$(if let (Some(request), Library::Referenced) = (&entry.fixture, library) => ,
                        $(for line in iter::chain(["\"\"\""], request.lines()).chain(["\"\"\""]) join ($['\r']) => $line)));
                $['\n']
            )
            $(format!("/// <summary>{WHOLE}</summary>"))
            public static ResourceValues Load(Func<string, string?>? source = null)
            {
                Resource<ResourceValues> values = new($(quoted(variables.app)), "ZIRBANA", static (variables, _) => new(
                    $(for entry in &variables.entries join (,$['\r']) => $(&entry.name).Find(variables))));
                return source is null ? values.Read() : values.Read(source);
            }
        }
        $['\n']
        $(passage(reading))
    };
    file(&variables.heading(), body)
}
