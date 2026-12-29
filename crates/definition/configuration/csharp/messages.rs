use core::iter;

use genco::lang::csharp;
use genco::quote;
use itertools::Itertools;
use serde_json::{Value, json};
use zirbana::names::DOTNET_MEMBERS;
use zirbana::resource::message::Scalar;

use super::{file, namespace};
use crate::messages::{Body, Declaration, Field, Messages, Others, Tag, Type, pascal, unique_names};
use crate::variables::Variables;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn render(variables: &Variables<'_>) -> String {
    let messages = &variables.messages;
    let extensions =
        messages.declarations.values().filter_map(|declaration| if let Body::Record { others: Others::Typed(value), .. } = &declaration.body { Some(annotated(messages, value)) } else { None });
    let extensions = extensions.collect_vec();
    let types = messages.declarations.keys().map(|name| annotated(messages, &Type::Named(name.clone())));
    let contracts = types.chain(extensions.iter().cloned()).map(|contract| if contract.ends_with('?') { format!("IReadOnlyList<{contract}>") } else { contract }).sorted().dedup();
    let body = quote! {
        namespace $(namespace(variables));
        $['\n']
        using System.Collections.Generic;
        $(if !extensions.is_empty() => using System.Linq;)
        using System.Text.Json;
        using System.Text.Json.Serialization;
        $(if !extensions.is_empty() => using System.Text.Json.Serialization.Metadata;)
        $['\n']
        $(for (name, declaration) in &messages.declarations => $(if let Some(declared) = declared(messages, name, declaration) => $declared$['\n']))
        $("/// <summary>Contracts of the messages, for apps that are trimmed or compiled ahead of time.</summary>")
        $(if !messages.cases.is_empty() => [JsonSourceGenerationOptions(AllowOutOfOrderMetadataProperties = true)])
        $(for contract in contracts => [JsonSerializable(typeof($contract))]$['\r'])
        public sealed partial class MessagesJson : JsonSerializerContext;
        $(if !extensions.is_empty() =>
            $['\n']
            public sealed partial class MessagesJson
            {
                internal static IReadOnlyDictionary<string, T> Read<T>(Dictionary<string, JsonElement> fields) =>
                    fields.ToDictionary(static field => field.Key, static field => field.Value.Deserialize(Contract<T>())!);
                $['\n']
                internal static Dictionary<string, JsonElement> Write<T>(IReadOnlyDictionary<string, T> fields) =>
                    fields.ToDictionary(static field => field.Key, static field => JsonSerializer.SerializeToElement(field.Value, Contract<T>()));
                $['\n']
                private static JsonTypeInfo<T> Contract<T>() => (JsonTypeInfo<T>)Default.GetTypeInfo(typeof(T))!;
            }
        )
    };
    file(&variables.heading("Messages"), &body)
}

// --- [DECLARATIONS]

fn declared(messages: &Messages<'_>, name: &str, Declaration { description, body }: &Declaration<'_>) -> Option<csharp::Tokens> {
    let declared: csharp::Tokens = match body {
        Body::Record { fields, others } => record(messages, name, &messages.fields(name, fields), others),
        Body::Words(words) => {
            let members = unique_names(DOTNET_MEMBERS.iter().copied().chain([name]), words.iter().map(|word| pascal(word.text)));
            quote! {
                [JsonConverter(typeof(JsonStringEnumConverter<$name>))]
                public enum $name
                {
                    $(for (word, member) in iter::zip(words, members) join ($['\n']) =>
                        $(word.description.as_deref().map(documentation))
                        [JsonStringEnumMemberName($(Value::from(word.text).to_string()))]
                        $member,
                    )
                }
            }
        }
        Body::Union { members, tag: Some(Tag { key, words }) } => quote! {
            [JsonPolymorphic(TypeDiscriminatorPropertyName = $(Value::from(*key).to_string()))]
            $(for (member, word) in iter::zip(members, words) => [JsonDerivedType(typeof($(annotated(messages, member))), $(Value::from(*word).to_string()))]$['\r'])
            public abstract record $name
            {
                private protected $name() { }
            }
        },
        Body::Alias(target) if messages.is_recursive(name) => {
            let base = collection(messages, target)?;
            quote!(public sealed class $name : $base;)
        }
        Body::Union { tag: None, .. } | Body::Alias(_) => return None,
    };
    Some(quote! {
        $(description.as_deref().map(documentation))
        $declared
    })
}

fn record(messages: &Messages<'_>, name: &str, fields: &[&Field<'_>], others: &Others<'_>) -> csharp::Tokens {
    let names = unique_names(DOTNET_MEMBERS.iter().copied().chain([name]), fields.iter().map(|field| pascal(field.key)).chain(["Others", "Extension"].map(str::to_owned)));
    let extension = if let Others::Typed(value) = others { names.last_chunk::<2>().map(|members| (annotated(messages, value), members)) } else { None };
    quote! {
        $(if matches!(others, Others::Refused) => [JsonUnmappedMemberHandling(JsonUnmappedMemberHandling.Disallow)])
        public sealed record $name$(if let Some(case) = messages.cases.get(name) { $[' ']: $(&case.union) })
        {
            $(for (field, member) in iter::zip(fields, &names) join ($['\n']) => $(property(messages, field, member)))
            $(if let Some((value, [typed, raw])) = extension =>
                $(if !fields.is_empty() => $['\n'])
                [JsonIgnore]
                public IReadOnlyDictionary<string, $(&value)> $typed
                {
                    get => MessagesJson.Read<$(&value)>($raw);
                    init => $raw = MessagesJson.Write(value);
                }
                $['\n']
                [JsonInclude, JsonExtensionData]
                internal Dictionary<string, JsonElement> $raw { get; set; } = new();
            )
        }
    }
}

fn property(messages: &Messages<'_>, Field { key, description, is_required, annotation }: &Field<'_>, member: &str) -> csharp::Tokens {
    let value = annotated(messages, annotation);
    let constant = match annotation {
        Type::Constant(constant) => Some(json!(constant).to_string()),
        Type::Word { word, .. } => Some(Value::from(*word).to_string()),
        Type::Scalar(_) | Type::List(_) | Type::Map(_) | Type::Nullable(_) | Type::Named(_) => None,
    };
    let (condition, declaration) = match (*is_required, constant) {
        (false, _) => (Some("WhenWritingNull"), format!("{}? {member} {{ get; init; }}", value.trim_end_matches('?'))),
        (true, Some(constant)) => (None, format!("{value} {member} => {constant};")),
        (true, None) => (value.ends_with('?').then_some("Never"), format!("required {value} {member} {{ get; init; }}")),
    };
    quote! {
        $(description.as_deref().map(documentation))
        [JsonPropertyName($(Value::from(*key).to_string()))$(if let Some(condition) = condition { , JsonIgnore(Condition = JsonIgnoreCondition.$condition) })]
        public $declaration
    }
}

fn documentation(text: &str) -> String { format!("/// <summary>{}</summary>", text.replace('&', "&amp;").replace('<', "&lt;")) }

// --- [ANNOTATIONS]

pub(super) fn annotated(messages: &Messages<'_>, annotation: &Type<'_>) -> String {
    let part = |annotation: &Type<'_>| annotated(messages, annotation);
    match annotation {
        Type::Scalar(scalar) => scalar_name(*scalar).to_owned(),
        Type::Constant(value) => scalar_name(Scalar::from(*value)).to_owned(),
        Type::Word { .. } => scalar_name(Scalar::String).to_owned(),
        Type::List(item) => format!("IReadOnlyList<{}>", part(item)),
        Type::Map(value) => format!("IReadOnlyDictionary<string, {}>", part(value)),
        Type::Nullable(value) => format!("{}?", part(value).trim_end_matches('?')),
        Type::Named(name) => match messages.declarations.get(name).map(|declaration| &declaration.body) {
            Some(Body::Alias(Type::Nullable(_))) if messages.is_recursive(name) => format!("{name}?"),
            Some(Body::Alias(target)) if !messages.is_recursive(name) => part(target),
            Some(Body::Union { members, tag: None }) => {
                let scalars = members.iter().map(|member| match member {
                    Type::Scalar(_) | Type::Constant(_) | Type::Word { .. } => part(member),
                    Type::List(_) | Type::Map(_) | Type::Nullable(_) | Type::Named(_) => "JsonElement".to_owned(),
                });
                scalars.dedup().exactly_one().unwrap_or_else(|_| "JsonElement".to_owned())
            }
            Some(Body::Record { .. } | Body::Words(_) | Body::Union { tag: Some(_), .. } | Body::Alias(_)) | None => name.clone(),
        },
    }
}

fn collection(messages: &Messages<'_>, annotation: &Type<'_>) -> Option<String> {
    match annotation {
        Type::List(item) => Some(format!("List<{}>", annotated(messages, item))),
        Type::Map(value) => Some(format!("Dictionary<string, {}>", annotated(messages, value))),
        Type::Nullable(value) => collection(messages, value),
        Type::Scalar(_) | Type::Constant(_) | Type::Word { .. } | Type::Named(_) => None,
    }
}

const fn scalar_name(scalar: Scalar) -> &'static str {
    match scalar {
        Scalar::String => "string",
        Scalar::Number => "double",
        Scalar::Integer => "long",
        Scalar::Boolean => "bool",
        Scalar::Null => "JsonElement?",
    }
}
