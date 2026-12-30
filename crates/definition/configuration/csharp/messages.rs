use core::{fmt, iter};
use std::collections::BTreeSet;

use genco::lang::csharp;
use genco::quote;
use itertools::Itertools;
use serde_json::Value;
use zirbana::names::DOTNET_MEMBERS;
use zirbana::resource::message::{Integer, JsonType, Scalar};

use super::{documentation, file, literal, namespace};
use crate::access::Access;
use crate::messages::{Body, Declaration, Field, Mark, Others, Type, Types, Union, Word, constant_type};
use crate::names::{pascal, unique_names};

// --- [VALUES] --------------------------------------------------------------------------

const CONTEXT: &str = "MessagesJson";

pub(super) const JSON: &str = "JsonElement";

const UNRECOGNIZED: &str = "Unrecognized";

const CONTEXT_MEMBERS: [&str; 8] = ["Boolean", "Default", "Double", "Int32", "Int64", "Options", "String", "UInt64"];

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Annotation {
    pub(super) name: String,
    pub(super) is_nullable: bool,
}

impl Annotation {
    pub(super) fn new(name: &str) -> Self { Self { name: name.to_owned(), is_nullable: false } }
}

impl fmt::Display for Annotation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}{}", self.name, if self.is_nullable { "?" } else { "" }) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render(access: &Access<'_>) -> String {
    let types = &access.messages.types;
    let body = quote! {
        namespace $(namespace(access));
        $['\n']
        using System.Collections.Generic;
        using System.Linq;
        using System.Text.Json;
        using System.Text.Json.Serialization;
        using System.Text.Json.Serialization.Metadata;
        $['\n']
        $(declarations(types, CONTEXT))
        $(context(types, CONTEXT, &[]))
    };
    file(&access.heading("Messages"), &body)
}

pub(super) fn context(types: &Types, name: &str, stated: &[&str]) -> csharp::Tokens {
    let declared = types.declarations.keys().map(|name| Type::Named(name.clone()));
    let described = types.annotations().cloned().chain(declared).map(|annotation| match spelled(types, &annotation) {
        nullable @ Annotation { is_nullable: true, .. } => format!("IReadOnlyList<{nullable}>"),
        Annotation { name, .. } => name,
    });
    let contracts = described.chain(stated.iter().map(|&contract| contract.to_owned())).collect::<BTreeSet<_>>();
    let contracts = contracts.iter().map(|contract| {
        let property = if CONTEXT_MEMBERS.contains(&contract.as_str()) { format!(", TypeInfoPropertyName = \"{contract}_\"") } else { String::new() };
        format!("[JsonSerializable(typeof({contract}){property})]")
    });
    quote! {
        $("/// <summary>Contracts of these types, for apps that are trimmed or compiled ahead of time.</summary>")
        [JsonSourceGenerationOptions(RespectNullableAnnotations = true)]
        $(for contract in contracts => $contract$['\r'])
        public sealed partial class $name : JsonSerializerContext;
    }
}

// --- [DECLARATIONS]

pub(super) fn declarations(types: &Types, context: &str) -> csharp::Tokens {
    let tuples = types.annotations().filter_map(|part| if let Type::Tuple { name, items } = part { Some((name, items)) } else { None }).unique();
    let declared = types.declarations.iter().filter_map(|(name, declaration)| declared(types, name, declaration));
    let declared = declared.chain(tuples.map(|(name, items)| tuple(types, name, items))).collect_vec();
    quote! {
        $(include_str!("JsonExtensions.cs").replace(CONTEXT, context))
        $['\n']
        $(for declaration in declared => $declaration$['\n'])
    }
}

fn declared(types: &Types, name: &str, Declaration { description, body }: &Declaration) -> Option<csharp::Tokens> {
    let declared: csharp::Tokens = match body {
        Body::Record { fields, others } => record(types, name, fields, others),
        Body::Words { words, is_open: true } => open_words(name, words),
        Body::Words { words, is_open: false } => enumeration(name, words),
        Body::Union(union) => cases(types, name, union),
        Body::Alias(target) if types.is_recursive(name) => {
            let base = collection(types, target)?;
            quote!(public sealed class $name : $base;)
        }
        Body::Alias(_) => return None,
    };
    Some(quote! {
        $(description.as_deref().map(|text| documentation("summary", text)))
        $declared
    })
}

fn enumeration(name: &str, words: &[Word]) -> csharp::Tokens {
    let members = unique_names(DOTNET_MEMBERS.iter().copied().chain([name]), words.iter().map(|word| pascal(&word.text)));
    quote! {
        [JsonConverter(typeof(JsonStringEnumConverter<$name>))]
        public enum $name
        {
            $(for (word, member) in iter::zip(words, members) join ($['\n']) =>
                $(word.description.as_deref().map(|text| documentation("summary", text)))
                [JsonStringEnumMemberName($(literal(&word.text)))]
                $member,
            )
        }
    }
}

fn open_words(name: &str, words: &[Word]) -> csharp::Tokens {
    let reserved = DOTNET_MEMBERS.iter().copied().chain([name, "Converter", "Parse", UNRECOGNIZED, "Word"]);
    let cases = &iter::zip(words, unique_names(reserved, words.iter().map(|word| pascal(&word.text)))).collect_vec();
    quote! {
        [JsonConverter(typeof($name.Converter))]
        public abstract record $name
        {
            private $name(string word) => Word = word;
            $['\n']
            public string Word { get; }
            $['\n']
            $(for (word, case) in cases join ($['\n']) =>
                $(word.description.as_deref().map(|text| documentation("summary", text)))
                public sealed record $case() : $name($(literal(&word.text)));
            )
            $['\n']
            $("/// <summary>Word that the schema of this version does not name.</summary>")
            public sealed record $UNRECOGNIZED(string Word) : $name(Word);
            $['\n']
            public static $name Parse(string word) => word switch
            {
                $(for (word, case) in cases => $(literal(&word.text)) => new $case(),$['\r'])
                _ => new $UNRECOGNIZED(word),
            };
            $['\n']
            internal sealed class Converter : JsonConverter<$name>
            {
                public override $name Read(ref Utf8JsonReader reader, System.Type type, JsonSerializerOptions options) => Parse(reader.GetString()!);
                $['\n']
                public override void Write(Utf8JsonWriter writer, $name value, JsonSerializerOptions options) => writer.WriteStringValue(value.Word);
                $['\n']
                public override $name ReadAsPropertyName(ref Utf8JsonReader reader, System.Type type, JsonSerializerOptions options) => Parse(reader.GetString()!);
                $['\n']
                public override void WriteAsPropertyName(Utf8JsonWriter writer, $name value, JsonSerializerOptions options) => writer.WritePropertyName(value.Word);
            }
        }
    }
}

fn cases(types: &Types, name: &str, Union { cases, is_open, .. }: &Union) -> csharp::Tokens {
    let labels = cases.iter().map(|case| pascal(&case.label)).map(|label| if types.declarations.contains_key(&label) { format!("{label}Case") } else { label });
    let labels = unique_names(DOTNET_MEMBERS.iter().copied().chain([name, "Converter", UNRECOGNIZED, "Value"]), labels);
    let cases = iter::zip(cases, labels).map(|(case, label)| {
        let is_derived = matches!(&case.annotation, Type::Named(record) if base(types, record) == Some(name));
        let content = annotated(types, &case.annotation);
        let (condition, read) = match &case.mark {
            Some(mark) => (condition(mark), format!("value.Read<{content}>(options)")),
            None => (format!("value.TryRead<{content}>(options, out var known)"), "known".to_owned()),
        };
        if is_derived {
            (None, format!("_ when {condition} => {read},"), format!("case {content} known: writer.Write(known, options); break;"))
        } else {
            let wrapper = format!("public sealed record {label}({content} Value) : {name};");
            (Some(wrapper), format!("_ when {condition} => new {label}({read}),"), format!("case {label} known: writer.Write(known.Value, options); break;"))
        }
    });
    let (wrappers, reads, writes): (Vec<_>, Vec<_>, Vec<_>) = cases.multiunzip();
    let other = if *is_open { format!("new {UNRECOGNIZED}(value)") } else { format!("throw new JsonException(\"No case of {name} has this form.\")") };
    quote! {
        [JsonConverter(typeof($name.Converter))]
        public abstract record $name
        {
            private protected $name() { }
            $['\n']
            $(for wrapper in wrappers.into_iter().flatten() => $wrapper$['\n'])
            $(if *is_open =>
                $("/// <summary>Case that the schema of this version does not name.</summary>")
                public sealed record $UNRECOGNIZED($JSON Value) : $name;
                $['\n']
            )
            internal sealed class Converter : JsonConverter<$name>
            {
                public override $name Read(ref Utf8JsonReader reader, System.Type type, JsonSerializerOptions options)
                {
                    $JSON value = $JSON.ParseValue(ref reader);
                    return value switch
                    {
                        $(for read in reads => $read$['\r'])
                        _ => $other,
                    };
                }
                $['\n']
                public override void Write(Utf8JsonWriter writer, $name value, JsonSerializerOptions options)
                {
                    switch (value)
                    {
                        $(for write in writes => $write$['\r'])
                        $(if *is_open => case $UNRECOGNIZED known: known.Value.WriteTo(writer); break;)
                    }
                }
            }
        }
    }
}

fn condition(mark: &Mark) -> String {
    match mark {
        Mark::Constant { key, values } => format!("value.Constant({}) is {}", literal(key), values.iter().map(constant).join(" or ")),
        Mark::Property(keys) => format!("value.Has({})", keys.iter().map(|key| literal(key)).join(", ")),
        Mark::Types(types) => types.iter().map(is_type).join(" || "),
    }
}

const fn is_type(word: JsonType) -> &'static str {
    match word {
        JsonType::Null => "value.ValueKind is JsonValueKind.Null",
        JsonType::Boolean => "value.ValueKind is JsonValueKind.True or JsonValueKind.False",
        JsonType::Integer => "value.IsInteger()",
        JsonType::Number => "value.ValueKind is JsonValueKind.Number",
        JsonType::String => "value.ValueKind is JsonValueKind.String",
        JsonType::Array => "value.ValueKind is JsonValueKind.Array",
        JsonType::Object => "value.ValueKind is JsonValueKind.Object",
    }
}

fn tuple(types: &Types, name: &str, items: &[Type]) -> csharp::Tokens {
    let (is_whole, refusal) = (format!("value.HasItems({})", items.len()), literal(&format!("{name} is a list of {}.", items.len())));
    let items = &iter::zip(0_usize.., items).map(|(index, item)| (index, index + 1, annotated(types, item))).collect_vec();
    let parameters = items.iter().map(|(_, number, annotation)| format!("{annotation} Item{number}")).join(", ");
    let read = items.iter().map(|(index, _, annotation)| format!("value[{index}].Read<{annotation}>(options)")).join(", ");
    quote! {
        [JsonConverter(typeof($name.Converter))]
        public sealed record $name($parameters)
        {
            internal sealed class Converter : JsonConverter<$name>
            {
                public override $name Read(ref Utf8JsonReader reader, System.Type type, JsonSerializerOptions options)
                {
                    $JSON value = $JSON.ParseValue(ref reader);
                    return $is_whole ? new($read) : throw new JsonException($refusal);
                }
                $['\n']
                public override void Write(Utf8JsonWriter writer, $name value, JsonSerializerOptions options)
                {
                    writer.WriteStartArray();
                    $(for (_, number, _) in items => $(format!("writer.Write(value.Item{number}, options);"))$['\r'])
                    writer.WriteEndArray();
                }
            }
        }
    }
}

fn record(types: &Types, name: &str, fields: &[Field], others: &Others) -> csharp::Tokens {
    let names = unique_names(DOTNET_MEMBERS.iter().copied().chain([name]), fields.iter().map(|field| pascal(&field.key)).chain(["Others", "Extension"].map(str::to_owned)));
    let extension = others.typed().and_then(|value| names.last_chunk::<2>().map(|members| (annotated(types, value), members)));
    let bases = &base(types, name).into_iter().chain(extension.is_some().then_some("IJsonOnDeserialized")).join(", ");
    quote! {
        $(if matches!(others, Others::Refused) => [JsonUnmappedMemberHandling(JsonUnmappedMemberHandling.Disallow)])
        public sealed record $name$(if !bases.is_empty() { $[' ']: $bases })
        {
            $(for (field, member) in iter::zip(fields, &names) join ($['\n']) => $(property(types, field, member)))
            $(if let Some((value, [typed, raw])) = extension =>
                $(if !fields.is_empty() => $['\n'])
                [JsonIgnore]
                public IReadOnlyDictionary<string, $(&value)> $typed
                {
                    get => $raw.Read<$(&value)>();
                    init => $raw = value.Write();
                }
                $['\n']
                [JsonInclude, JsonExtensionData]
                internal Dictionary<string, $JSON> $raw { get; set; } = new();
                $['\n']
                void IJsonOnDeserialized.OnDeserialized() => _ = $typed;
            )
        }
    }
}

fn base<'types>(types: &'types Types, record: &str) -> Option<&'types str> {
    let is_record = types.declarations.get(record).is_some_and(|declaration| matches!(declaration.body, Body::Record { .. }));
    types.union_of(record).filter(|_| is_record).map(|(union, _)| union)
}

fn property(types: &Types, Field { key, description, is_required, is_deprecated, annotation }: &Field, member: &str) -> csharp::Tokens {
    let value = spelled(types, annotation);
    let constant = match annotation {
        Type::Constants(values) => values.iter().exactly_one().ok().map(constant),
        Type::Word { word, .. } => Some(literal(word)),
        Type::Any | Type::Scalar(_) | Type::List(_) | Type::Map { .. } | Type::Tuple { .. } | Type::Nullable(_) | Type::Named(_) => None,
    };
    let is_demanded = *is_required && constant.is_none();
    let (condition, declaration) = match constant {
        _ if !is_required => (Some("WhenWritingNull"), format!("{}? {member} {{ get; init; }}", value.name)),
        Some(constant) => (None, format!("{value} {member} => {constant};")),
        None => (value.is_nullable.then_some("Never"), format!("required {value} {member} {{ get; init; }}")),
    };
    quote! {
        $(description.as_deref().map(|text| documentation("summary", text)))
        $(if *is_deprecated && !is_demanded => [System.Obsolete])
        [JsonPropertyName($(literal(key)))$(if let Some(condition) = condition { , JsonIgnore(Condition = JsonIgnoreCondition.$condition) })]
        public $declaration
    }
}

fn constant(value: &Value) -> String {
    match value {
        Value::Number(number) => format!("{number}{}", if number.is_i64() { "L" } else { "UL" }),
        Value::Null | Value::Bool(_) | Value::String(_) | Value::Array(_) | Value::Object(_) => value.to_string(),
    }
}

// --- [ANNOTATIONS]

pub(super) fn annotated(types: &Types, annotation: &Type) -> String { spelled(types, annotation).to_string() }

pub(super) fn spelled(types: &Types, annotation: &Type) -> Annotation {
    let name = match annotation {
        Type::Nullable(value) => return Annotation { is_nullable: true, ..spelled(types, value) },
        Type::Scalar(Scalar::Null) => return Annotation { name: JSON.to_owned(), is_nullable: true },
        Type::Any => JSON.to_owned(),
        Type::Scalar(scalar) => scalar_name(*scalar).to_owned(),
        Type::Constants(values) => scalar_name(constant_type(values)).to_owned(),
        Type::Word { .. } => scalar_name(Scalar::String).to_owned(),
        Type::List(item) => format!("IReadOnlyList<{}>", spelled(types, item)),
        Type::Map { names, values } => format!("IReadOnlyDictionary<{}, {}>", names.as_deref().unwrap_or("string"), spelled(types, values)),
        Type::Tuple { name, .. } => name.clone(),
        Type::Named(name) => match types.declarations.get(name).map(|declaration| &declaration.body) {
            Some(Body::Alias(target)) if types.is_recursive(name) => return Annotation { name: name.clone(), is_nullable: matches!(target, Type::Nullable(_)) },
            Some(Body::Alias(target)) => return spelled(types, target),
            Some(Body::Record { .. } | Body::Words { .. } | Body::Union(_)) | None => name.clone(),
        },
    };
    Annotation { name, is_nullable: false }
}

fn collection(types: &Types, annotation: &Type) -> Option<String> {
    match annotation {
        Type::List(item) => Some(format!("List<{}>", spelled(types, item))),
        Type::Map { names, values } => Some(format!("Dictionary<{}, {}>", names.as_deref().unwrap_or("string"), spelled(types, values))),
        Type::Nullable(value) => collection(types, value),
        Type::Any | Type::Scalar(_) | Type::Constants(_) | Type::Word { .. } | Type::Tuple { .. } | Type::Named(_) => None,
    }
}

fn scalar_name(scalar: Scalar) -> &'static str {
    match scalar {
        Scalar::String => "string",
        Scalar::Number => "double",
        Scalar::Integer(integer) => integer_name(integer),
        Scalar::Boolean => "bool",
        Scalar::Null => JSON,
    }
}

fn integer_name(integer: Integer) -> &'static str {
    match integer {
        integer if integer.is_within(&(i32::MIN.into()..=i32::MAX.into())) => "int",
        integer if integer.is_unsigned() && !integer.is_within(&(i64::MIN.into()..=i64::MAX.into())) => "ulong",
        _ => "long",
    }
}
