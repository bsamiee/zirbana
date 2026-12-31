use core::{fmt, iter};
use std::collections::BTreeSet;

use genco::lang::csharp;
use genco::quote;
use heck::{ToLowerCamelCase, ToSnakeCase};
use itertools::Itertools;
use serde_json::Value;
use zirbana::names::DOTNET_MEMBERS;
use zirbana::resource::message::{Integer, JsonType, Scalar};

use crate::names::{case_names, pascal, unique_names};
use crate::types::{Body, Case, Declaration, Field, Mark, Others, Shape, Tag, Type, Types, Union, Word, constant_type};

// --- [VALUES] --------------------------------------------------------------------------

pub const JSON: &str = "JsonElement";

const UNRECOGNIZED: &str = "Unrecognized";

const CONTEXT_MEMBERS: [&str; 8] = ["Boolean", "Default", "Double", "Int32", "Int64", "Options", "String", "UInt64"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Annotation {
    pub name: String,
    pub is_nullable: bool,
}

impl Annotation {
    pub fn new(name: impl Into<String>) -> Self { Self { name: name.into(), is_nullable: false } }

    fn contract(&self) -> String { if self.is_nullable { format!("IReadOnlyList<{self}>") } else { self.name.clone() } }
}

impl fmt::Display for Annotation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}{}", self.name, if self.is_nullable { "?" } else { "" }) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Naming {
    Stated,
    CamelCase,
    SnakeCaseLower,
}

impl Naming {
    fn gives(self, key: &str, member: &str) -> bool {
        match self {
            Self::Stated => false,
            Self::CamelCase => member.to_lower_camel_case() == key,
            Self::SnakeCaseLower => member.to_snake_case() == key && !key.contains(|digit: char| digit.is_ascii_digit()),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Spelling<'types> {
    pub types: &'types Types,
    pub context: &'types str,
    pub formats: &'types [(&'types str, &'types str)],
    pub naming: Naming,
    pub has_unions: bool,
}

impl<'types> Spelling<'types> {
    pub const fn new(types: &'types Types, context: &'types str) -> Self { Self { types, context, formats: &[], naming: Naming::Stated, has_unions: false } }

    // --- [ANNOTATIONS]

    pub fn annotation(self, annotation: &Type) -> Annotation {
        annotation.render(&|shape| match shape {
            Shape::Formatted(format) => Annotation::new(self.formats.iter().find(|(known, _)| *known == format).map_or("string", |&(_, name)| name)),
            shape => spell(shape, |name| self.named(name)),
        })
    }

    fn named(self, name: String) -> Annotation {
        match self.types.target(&name) {
            Some(target) if self.types.is_recursive(&name) => Annotation { name, is_nullable: matches!(target.0, Shape::Nullable(_)) },
            Some(target) => self.annotation(target),
            None => Annotation::new(name),
        }
    }

    fn base(self, record: &str) -> Option<(&'types str, &'types Union)> {
        let is_record = self.types.declarations.get(record).is_some_and(|declaration| matches!(declaration.body, Body::Record { .. }));
        self.types.union_of(record).filter(|(_, union)| is_record && (!self.has_unions || matches!(union.tag, Some(Tag::Internal(_)))))
    }

    // --- [CONTRACTS]

    fn contracts(self) -> BTreeSet<String> {
        let hidden = |annotation: &'types Type| if let Shape::Tuple { items, .. } = &annotation.0 { items.iter().map(|item| self.annotation(item)).collect_vec() } else { Vec::new() };
        if !self.has_unions {
            let declared = self.types.declarations.keys().map(|name| self.named(name.clone()));
            return self.types.annotations().map(|annotation| self.annotation(annotation)).chain(declared).map(|annotation| annotation.contract()).collect();
        }
        let read = self.types.declarations.values().filter_map(|declaration| if let Body::Record { fields, others } = &declaration.body { Some((fields, others)) } else { None });
        let read = read.flat_map(|(fields, others)| fields.iter().filter(|field| is_told_apart(field)).map(|field| &field.annotation).chain(others.typed()));
        self.types.annotations().flat_map(hidden).chain(read.map(|annotation| self.annotation(annotation))).map(|annotation| annotation.contract()).collect()
    }

    pub fn contexts(self, stated: impl IntoIterator<Item = String>) -> csharp::Tokens {
        let contracts = self.contracts().into_iter().chain(stated).collect::<BTreeSet<_>>();
        let contracts = contracts.iter().map(|contract| {
            let property = if CONTEXT_MEMBERS.contains(&contract.as_str()) { format!(", TypeInfoPropertyName = \"{contract}_\"") } else { String::new() };
            format!("[JsonSerializable(typeof({contract}){property})]")
        });
        quote!($(for contract in contracts => $contract$['\r']))
    }

    // --- [DECLARATIONS]

    pub fn declarations(self, access: impl Fn(&str) -> Option<&'static str>) -> csharp::Tokens {
        let tuples = self.types.annotations().filter_map(|part| if let Shape::Tuple { name, items } = &part.0 { Some((name, items)) } else { None }).unique();
        let tuples = tuples.filter_map(|(name, items)| Some(self.tuple(access(name)?, name, items)));
        let words = self.types.annotations().filter_map(|part| if let Shape::Word { name, word } = &part.0 { Some((name, word)) } else { None }).unique();
        let words =
            words.filter(|(name, _)| self.has_unions && self.is_case(name)).filter_map(|(name, word)| Some(enumeration(access(name)?, name, &[Word { text: word.clone(), description: None }])));
        let declared = self.types.declarations.iter().filter_map(|(name, declaration)| self.declared(access(name)?, name, declaration));
        let declared = declared.chain(words).chain(tuples).collect_vec();
        quote!($(for declaration in declared join ($['\n']) => $declaration))
    }

    pub fn extensions(self) -> String { include_str!("csharp/JsonExtensions.cs").trim_end().replace("MessagesJson", self.context) }

    fn is_case(self, word: &str) -> bool {
        self.types.declarations.values().flat_map(|declaration| declaration.body.cases()).any(|case| matches!(&case.annotation.0, Shape::Word { name, .. } if name == word))
    }

    fn declared(self, access: &str, name: &str, Declaration { description, is_generic, body }: &'types Declaration) -> Option<csharp::Tokens> {
        let target = &if *is_generic { format!("{name}<T>") } else { name.to_owned() };
        let declared: csharp::Tokens = match body {
            Body::Record { fields, others } => self.record(access, name, target, fields, others),
            Body::Words { words, is_open: true } => self.open_words(access, name, words),
            Body::Words { words, is_open: false } => enumeration(access, name, words),
            Body::Union(union @ Union { tag: Some(Tag::Internal(key)), .. }) if self.has_unions => tagged(access, name, target, key, union, *is_generic),
            Body::Union(union) if self.has_unions => self.union(access, name, target, union, *is_generic),
            Body::Union(union) => self.cases(access, name, union),
            Body::Alias(aliased) if self.types.is_recursive(name) => {
                let base = self.collection(aliased)?;
                quote!($access sealed class $name : $base;)
            }
            Body::Alias(_) => return None,
        };
        Some(quote! {
            $(description.as_deref().map(|text| documentation("summary", text)))
            $declared
        })
    }

    fn collection(self, annotation: &Type) -> Option<String> {
        match &annotation.0 {
            Shape::List { item, .. } => Some(format!("List<{}>", self.annotation(item))),
            Shape::Map { names, values } => Some(format!("Dictionary<{}, {}>", names.as_deref().unwrap_or("string"), self.annotation(values))),
            Shape::Nullable(value) => self.collection(value),
            _ => None,
        }
    }

    // --- [WORDS]

    fn open_words(self, access: &str, name: &str, words: &[Word]) -> csharp::Tokens {
        let reserved = DOTNET_MEMBERS.iter().copied().chain([name, "Converter", "Parse", UNRECOGNIZED, "Word"]);
        let cases = &iter::zip(words, case_names(reserved, words.iter().map(|word| pascal(&word.text)))).collect_vec();
        let (converter, modifier) = if self.has_unions { (format!("WordConverter<{name}>"), "closed") } else { (format!("{name}.Converter"), "abstract") };
        quote! {
            [JsonConverter(typeof($converter))]
            $access $modifier record $name$(if self.has_unions { $[' ']: IWord<$name> })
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
                public sealed override string ToString() => Word;
                $(if !self.has_unions =>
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
                )
            }
        }
    }

    // --- [UNIONS]

    fn union(self, access: &str, name: &str, target: &str, Union { cases, is_open, .. }: &Union, is_generic: bool) -> csharp::Tokens {
        let is_open = *is_open && !is_generic && !cases.iter().any(|case| case.annotation.0 == Shape::Any);
        let types = cases.iter().map(|case| if let Shape::Word { name, .. } = &case.annotation.0 { name.clone() } else { self.annotation(&case.annotation).to_string() }).collect_vec();
        let declared = types.iter().map(String::as_str).chain(is_open.then_some(JSON)).unique().join(", ");
        let kinds = cases.iter().map(|case| if let Some(Mark::Types(kinds)) = &case.mark { Some(*kinds) } else { None }).collect::<Option<Vec<_>>>();
        let is_told_by_type =
            !is_open && kinds.is_some_and(|kinds| kinds.into_iter().flat_map(|kinds| kinds.iter().map(|kind| if kind == JsonType::Integer { JsonType::Number } else { kind })).all_unique());
        let arms = iter::zip(cases, &types).filter_map(|(case, own)| Some(format!("_ when {} => typeof({own}),", self.recognized(case, is_open)?))).collect_vec();
        let unmarked = iter::zip(cases, &types).find(|(case, _)| case.mark.is_none()).map(|(_, own)| own.as_str());
        let other = unmarked.or(is_open.then_some(JSON)).map_or_else(|| "null".to_owned(), |own| format!("typeof({own})"));
        let classifier = &format!("{name}Classifier");
        if is_generic || is_told_by_type {
            return quote!($access union $target($declared););
        }
        quote! {
            [JsonUnion(TypeClassifier = typeof($classifier))]
            $access union $target($declared);
            $['\n']
            $access sealed class $classifier : Operations.AlternativeClassifier<$name>
            {
                protected override System.Type? Select($JSON value) => value switch
                {
                    $(for arm in arms => $arm$['\r'])
                    _ => $other,
                };
            }
        }
    }

    fn recognized(self, Case { mark, annotation, .. }: &Case, is_open: bool) -> Option<String> {
        let mark = mark.as_ref()?;
        let record = self.types.resolved(annotation).declared().and_then(|name| self.types.declarations.get(name)?.body.fields());
        let required = record.filter(|_| is_open).into_iter().flatten().filter(|field| field.is_required).map(|field| &field.key).collect_vec();
        let (is_implied, named) = match mark {
            Mark::Types(_) => (!required.is_empty(), None),
            Mark::Property(keys) => (keys.iter().all(|key| required.contains(&key)), None),
            Mark::Constant { key, .. } | Mark::Kind { key, .. } => (false, Some(key)),
        };
        let required = required.into_iter().filter(|key| named != Some(*key)).map(|key| condition(&Mark::Property([key.clone()].into())));
        Some((!is_implied).then(|| condition(mark)).into_iter().chain(required).join(" && "))
    }

    fn cases(self, access: &str, name: &str, Union { cases, is_open, .. }: &Union) -> csharp::Tokens {
        let labels = cases.iter().map(|case| pascal(&case.label)).map(|label| if self.types.declarations.contains_key(&label) { format!("{label}Case") } else { label });
        let labels = case_names(DOTNET_MEMBERS.iter().copied().chain([name, "Converter", UNRECOGNIZED, "Value"]), labels);
        let cases = iter::zip(cases, labels).map(|(case, label)| {
            let is_derived = matches!(&case.annotation.0, Shape::Named(record) if self.base(record).is_some_and(|(union, _)| union == name));
            let content = self.annotation(&case.annotation);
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
            $access abstract record $name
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

    // --- [RECORDS]

    fn tuple(self, access: &str, name: &str, items: &[Box<Type>]) -> csharp::Tokens {
        let (is_whole, refusal) = (format!("value.HasItems({})", items.len()), literal(&format!("{name} is a list of {}.", items.len())));
        let items = &iter::zip(0_usize.., items).map(|(index, item)| (index, index + 1, self.annotation(item))).collect_vec();
        let parameters = items.iter().map(|(_, number, annotation)| format!("{annotation} Item{number}")).join(", ");
        let read = items.iter().map(|(index, _, annotation)| format!("value[{index}].Read<{annotation}>(options)")).join(", ");
        quote! {
            [JsonConverter(typeof($name.Converter))]
            $access sealed record $name($parameters)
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

    fn record(self, access: &str, name: &str, target: &str, fields: &[Field], others: &Others) -> csharp::Tokens {
        let base = self.base(name);
        let tag = base.and_then(|(_, union)| if let Some(Tag::Internal(key)) = &union.tag { Some(key) } else { None }).filter(|_| self.has_unions);
        let fields = fields.iter().filter(|field| Some(&field.key) != tag).collect_vec();
        let names = unique_names(DOTNET_MEMBERS.iter().copied().chain([name]), fields.iter().map(|field| pascal(&field.key)).chain(["Others", "Extension"].map(str::to_owned)));
        let extension = others.typed().and_then(|value| names.last_chunk::<2>().map(|members| (self.annotation(value).to_string(), members)));
        let base = base.map(|(union, _)| if target == name { union.to_owned() } else { format!("{union}<T>") });
        let bases = &base.into_iter().chain(extension.is_some().then(|| "IJsonOnDeserialized".to_owned())).join(", ");
        let heading: csharp::Tokens = quote! {
            $(if matches!(others, Others::Refused) => [JsonUnmappedMemberHandling(JsonUnmappedMemberHandling.Disallow)])
            $access sealed record $target$(if !bases.is_empty() { $[' ']: $bases })
        };
        if fields.is_empty() && extension.is_none() {
            return quote!($heading;);
        }
        quote! {
            $heading
            {
                $(for (field, member) in iter::zip(&fields, &names) join ($['\r']) => $(self.property(field, member)))
                $(if let Some((value, [typed, raw])) = extension =>
                    $(if !fields.is_empty() => $['\n'])
                    [JsonIgnore] public IReadOnlyDictionary<string, $(&value)> $typed
                    {
                        get => $raw.Read<$(&value)>();
                        init => $raw = value.Write();
                    }
                    $['\n']
                    [JsonInclude, JsonExtensionData] internal Dictionary<string, $JSON> $raw { get; set; } = new();
                    $['\n']
                    void IJsonOnDeserialized.OnDeserialized() => _ = $typed;
                )
            }
        }
    }

    fn property(self, field: &Field, member: &str) -> csharp::Tokens {
        let Field { key, description, is_required, is_deprecated, annotation, .. } = field;
        let value = self.annotation(annotation);
        let constant = match &annotation.0 {
            Shape::Constants(values) => values.iter().exactly_one().ok().map(constant),
            Shape::Word { word, .. } => Some(literal(word)),
            _ => None,
        };
        let is_demanded = *is_required && constant.is_none();
        let (condition, declaration) = match constant {
            _ if self.has_unions && is_told_apart(field) => (Some("WhenWritingDefault"), format!("Optional<{value}> {member} {{ get; init; }}")),
            _ if !is_required => ((!self.has_unions).then_some("WhenWritingNull"), format!("{}? {member} {{ get; init; }}", value.name)),
            Some(constant) => (None, format!("{value} {member} => {constant};")),
            None => (value.is_nullable.then_some("Never"), format!("required {value} {member} {{ get; init; }}")),
        };
        let obsolete = (*is_deprecated && !is_demanded).then(|| "System.Obsolete".to_owned());
        let name = (!self.naming.gives(key, member)).then(|| format!("JsonPropertyName({})", literal(key)));
        let attributes = obsolete.into_iter().chain(name).chain(condition.map(|condition| format!("JsonIgnore(Condition = JsonIgnoreCondition.{condition})"))).join(", ");
        quote! {
            $(description.as_deref().map(|text| documentation("summary", text)))
            $(if !attributes.is_empty() { [$attributes]$[' '] })public $declaration
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ANNOTATIONS]

pub(crate) fn spell(shape: Shape<Annotation>, named: impl Fn(String) -> Annotation) -> Annotation {
    match shape {
        Shape::Nullable(value) => Annotation { is_nullable: true, ..value },
        Shape::Scalar(Scalar::Null) => Annotation { name: JSON.to_owned(), is_nullable: true },
        Shape::Any => Annotation::new(JSON),
        Shape::Scalar(scalar) => Annotation::new(scalar_name(scalar)),
        Shape::Constants(values) => Annotation::new(scalar_name(constant_type(&values))),
        Shape::Word { .. } | Shape::Formatted(_) => Annotation::new("string"),
        Shape::List { item, .. } => Annotation::new(format!("IReadOnlyList<{item}>")),
        Shape::Map { names, values } => Annotation::new(format!("IReadOnlyDictionary<{}, {values}>", names.map_or_else(|| "string".to_owned(), |names| named(names).name))),
        Shape::Tuple { name, .. } => Annotation::new(name),
        Shape::Named(name) => named(name),
        Shape::Applied { name, argument } => Annotation::new(format!("{}<{argument}>", named(name).name)),
        Shape::Parameter => Annotation::new("T"),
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
        integer if integer.is_within(&(0..=u32::MAX.into())) => "uint",
        integer if integer.is_unsigned() && !integer.is_within(&(i64::MIN.into()..=i64::MAX.into())) => "ulong",
        _ => "long",
    }
}

fn constant(value: &Value) -> String {
    match value {
        Value::Number(number) => format!("{number}{}", if number.is_i64() { "L" } else { "UL" }),
        Value::Null | Value::Bool(_) | Value::String(_) | Value::Array(_) | Value::Object(_) => value.to_string(),
    }
}

const fn is_told_apart(field: &Field) -> bool { !field.is_required && field.has_default && matches!(field.annotation.0, Shape::Nullable(_)) }

// --- [DECLARATIONS]

fn enumeration(access: &str, name: &str, words: &[Word]) -> csharp::Tokens {
    let members = case_names(DOTNET_MEMBERS.iter().copied().chain([name]), words.iter().map(|word| pascal(&word.text)));
    quote! {
        [JsonConverter(typeof(JsonStringEnumConverter<$name>))]
        $access enum $name
        {
            $(for (word, member) in iter::zip(words, members) join ($['\r']) =>
                $(word.description.as_deref().map(|text| documentation("summary", text)))
                [JsonStringEnumMemberName($(literal(&word.text)))] $member,
            )
        }
    }
}

fn tagged(access: &str, name: &str, target: &str, key: &str, Union { cases, is_open, .. }: &Union, is_generic: bool) -> csharp::Tokens {
    let parameters = if is_generic { "<>" } else { "" };
    let derived = cases.iter().filter_map(|Case { label, annotation, .. }| Some(format!("[JsonDerivedType(typeof({}{parameters}), {})]", annotation.declared()?, literal(label))));
    let is_open = *is_open && !is_generic;
    let classifier = if is_open { format!(", TypeClassifier = typeof(Operations.CaseClassifier<{name}>)") } else { String::new() };
    let unrecognized = &format!("{name}{UNRECOGNIZED}");
    quote! {
        [JsonPolymorphic(TypeDiscriminatorPropertyName = $(literal(key))$classifier)]
        $(for case in derived => $case$['\r'])
        $(if is_open => [JsonDerivedType(typeof($unrecognized))])
        $access closed record $target;
        $(if is_open =>
            $['\n']
            $access sealed record $unrecognized : $name
            {
                [JsonExtensionData] public IDictionary<string, $JSON> Fields { get; set; } = new Dictionary<string, $JSON>();
            }
        )
    }
}

// --- [CONDITIONS]

fn condition(mark: &Mark) -> String {
    match mark {
        Mark::Constant { key, values } => format!("value.Constant({}) is {}", literal(key), values.iter().map(constant).join(" or ")),
        Mark::Property(keys) => format!("value.Has({})", keys.iter().map(|key| literal(key)).join(", ")),
        Mark::Kind { key, types } =>
            format!("value.ValueKind is JsonValueKind.Object && value.TryGetProperty({}, out var part) && ({})", literal(key), types.iter().map(|word| is_type("part", word)).join(" || ")),
        Mark::Types(types) => types.iter().map(|word| is_type("value", word)).join(" || "),
    }
}

fn is_type(value: &str, word: JsonType) -> String {
    let kind = match word {
        JsonType::Integer => return format!("{value}.IsInteger()"),
        JsonType::Null => "Null",
        JsonType::Boolean => "True or JsonValueKind.False",
        JsonType::Number => "Number",
        JsonType::String => "String",
        JsonType::Array => "Array",
        JsonType::Object => "Object",
    };
    format!("{value}.ValueKind is JsonValueKind.{kind}")
}

// --- [TEXT]

pub fn literal(text: &str) -> String { format!("\"{}\"", escaped(text)) }

pub fn escaped(text: &str) -> String {
    let quoted = Value::from(text).to_string();
    let content = quoted.strip_prefix('"').and_then(|content| content.strip_suffix('"')).unwrap_or_default();
    ['\u{85}', '\u{2028}', '\u{2029}'].into_iter().fold(content.to_owned(), |content, separator| content.replace(separator, &format!("\\u{:04x}", u32::from(separator))))
}

pub fn documentation(tag: &str, text: &str) -> String {
    let text = text.split_whitespace().join(" ").replace('&', "&amp;").replace('<', "&lt;");
    let parts = iter::zip(text.split('`'), [false, true].into_iter().cycle()).filter(|(part, _)| !part.is_empty());
    let text = parts.map(|(part, is_code)| if is_code { format!("<c>{part}</c>") } else { part.to_owned() }).collect::<String>();
    format!("/// <{tag}>{text}</{}>", tag.split(' ').next().unwrap_or(tag))
}
