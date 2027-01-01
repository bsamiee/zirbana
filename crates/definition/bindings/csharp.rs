use core::{fmt, iter, slice};
use std::collections::BTreeSet;

use genco::lang::csharp;
use genco::quote;
use genco::tokens::FormatInto;
use itertools::Itertools;
use serde_json::Value;
use zirbana::names::DOTNET_MEMBERS;
use zirbana::resource::message::{Integer, JsonType, JsonTypeSet, Scalar};

use crate::names::{case_names, pascal, unique_names};
use crate::types::{Body, Case, Declaration, Field, Mark, Others, Reading, Shape, Type, Types, Union, Word, constant_type};

// --- [VALUES] --------------------------------------------------------------------------

pub const JSON: &str = "JsonElement";

const UNRECOGNIZED: &str = "Unrecognized";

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

#[derive(Debug, Clone, Copy)]
pub struct Spelling<'types> {
    pub types: &'types Types,
    pub context: &'types str,
    pub formats: &'types [(&'types str, &'types str)],
    pub(crate) dialect: Dialect,
}

impl<'types> Spelling<'types> {
    pub const fn new(types: &'types Types, context: &'types str) -> Self { Self { types, context, formats: &[], dialect: Dialect::NESTED } }

    // --- [ANNOTATIONS]

    pub fn annotation(self, annotation: &Type) -> Annotation {
        annotation.render(&|shape| match shape {
            Shape::Formatted(format) => Annotation::new(self.formats.iter().find(|(known, _)| *known == format).map_or("string", |&(_, name)| name)),
            shape => spell(shape, |name| self.named(name)),
        })
    }

    fn named(self, name: String) -> Annotation {
        match self.types.declarations.get(&name).map(|own| &own.body) {
            Some(Body::Alias(target)) => self.annotation(target),
            Some(Body::Recursive(target)) => Annotation { name, is_nullable: matches!(target.0, Shape::Nullable(_)) },
            Some(Body::Record { .. } | Body::Words { .. } | Body::Union(_)) | None => Annotation::new(name),
        }
    }

    fn base(self, record: &str) -> Option<(&'types str, &'types [String])> {
        let (union, Union { reading, .. }) = self.types.union_of(record)?;
        self.types.declarations.get(record)?.body.fields().and_then(|_| Some((union, (self.dialect.derives)(reading)?)))
    }

    // --- [CONTRACTS]

    pub fn contexts(self, stated: impl IntoIterator<Item = String>) -> csharp::Tokens {
        const CONTEXT_MEMBERS: [&str; 8] = ["Boolean", "Default", "Double", "Int32", "Int64", "Options", "String", "UInt64"];
        let contracts = (self.dialect.contracts)(self).iter().map(Annotation::contract).chain(stated).collect::<BTreeSet<_>>();
        let contracts = contracts.iter().map(|contract| {
            let property = if CONTEXT_MEMBERS.contains(&contract.as_str()) { format!(", TypeInfoPropertyName = \"{contract}_\"") } else { String::new() };
            format!("[JsonSerializable(typeof({contract}){property})]")
        });
        quote!($(for contract in contracts => $contract$['\r']))
    }

    fn every_contract(self) -> Vec<Annotation> {
        let declared = self.types.declarations.keys().map(|name| self.named(name.clone()));
        self.types.annotations().map(|annotation| self.annotation(annotation)).chain(declared).collect()
    }

    fn unseen_contracts(self) -> Vec<Annotation> {
        let items = self.types.annotations().filter_map(|annotation| if let Shape::Tuple { items, .. } = &annotation.0 { Some(items) } else { None }).flatten().map(|item| &**item);
        let read = self.types.declarations.values().filter_map(|declaration| if let Body::Record { fields, others } = &declaration.body { Some((fields, others)) } else { None });
        let read = read.flat_map(|(fields, others)| fields.iter().filter(|field| is_told_apart(field)).map(|field| &field.annotation).chain(others.typed()));
        items.chain(read).map(|annotation| self.annotation(annotation)).collect()
    }

    // --- [DECLARATIONS]

    pub fn declarations(self, access: impl Fn(&str) -> Option<&'static str>) -> csharp::Tokens {
        let tuples = self.types.annotations().filter_map(|part| if let Shape::Tuple { name, items } = &part.0 { Some((name, items)) } else { None }).unique();
        let tuples = tuples.filter_map(|(name, items)| Some(self.tuple(access(name)?, name, items)));
        let declared = self.types.declarations.iter().filter_map(|(name, own)| self.declared(Head { access: access(name)?, name, is_generic: own.is_generic }, own));
        quote!($(for declaration in declared.chain(tuples) join ($['\n']) => $declaration))
    }

    pub fn extensions(self) -> String { include_str!("csharp/JsonExtensions.cs").trim_end().replace("MessagesJson", self.context) }

    fn declared(self, head: Head<'_>, Declaration { description, body, .. }: &Declaration) -> Option<csharp::Tokens> {
        let Head { access, name, .. } = head;
        let declared = match body {
            Body::Record { fields, others } => self.record(head, fields, others),
            Body::Words { words, is_open: true } => self.open_words(head, words),
            Body::Words { words, is_open: false } => enumeration(access, name, words),
            Body::Union(union) => (self.dialect.union)(self, head, union),
            Body::Recursive(target) => {
                let value = if let Shape::Nullable(value) = &target.0 { value } else { target };
                quote!($access sealed class $name : $(self.annotation(value).name.strip_prefix("IReadOnly")?);)
            }
            Body::Alias(_) => return None,
        };
        Some(described(description.as_deref(), declared))
    }

    fn open_words(self, Head { access, name, .. }: Head<'_>, words: &[Word]) -> csharp::Tokens {
        let reserved = DOTNET_MEMBERS.iter().copied().chain([name, "Converter", "Parse", UNRECOGNIZED, "Word"]);
        let names = case_names(reserved, words.iter().map(|word| pascal(&word.text)));
        let read = iter::zip(words, &names).map(|(word, case)| format!("{} => new {case}()", literal(&word.text)));
        let cases = iter::zip(words, &names).map(|(word, case)| described(word.description.as_deref(), format!("public sealed record {case}() : {name}({});", literal(&word.text))));
        let [modifier, converter, bases, nested] = self.dialect.words.map(|text| text.trim().replace("Words", name));
        let opening = [quote!(private $name(string word) => Word = word;), quote!(public string Word { get; })];
        let closing = [
            described(Some("Word that the schema of this version does not name."), format!("public sealed record {UNRECOGNIZED}(string Word) : {name}(Word);")),
            quote!(public static $name Parse(string word) => $(switch("word", read, &format!("new {UNRECOGNIZED}(word)")));),
            quote!(public sealed override string ToString() => Word;),
        ];
        let nested = Some(nested).filter(|text| !text.is_empty()).map(|text| quote!($text));
        block(&quote!([JsonConverter(typeof($converter))]$['\r']$access $modifier record $name $bases), opening.into_iter().chain(cases).chain(closing).chain(nested))
    }

    // --- [UNIONS]

    fn classified(self, head: Head<'_>, Union { cases, reading, is_open }: &Union) -> csharp::Tokens {
        let Head { access, name, is_generic } = head;
        let is_open = *is_open && !is_generic && !cases.iter().any(|case| case.annotation.0 == Shape::Any);
        if let Reading::Tag(key) = reading {
            return tagged(head, key, cases, is_open);
        }
        let types = cases.iter().map(|case| if let Shape::Word { name, .. } = &case.annotation.0 { name.clone() } else { self.annotation(&case.annotation).to_string() }).collect_vec();
        let union = format!("{access} union {head}({});", types.iter().map(String::as_str).chain(is_open.then_some(JSON)).unique().join(", "));
        let words = cases.iter().filter_map(|case| if let Shape::Word { name, word } = &case.annotation.0 { Some(enumeration(access, name, slice::from_ref(word))) } else { None });
        if is_generic || *reading == Reading::Type && !is_open {
            return quote!($union$(for word in words => $['\n']$word));
        }
        let arms = iter::zip(cases, &types).filter_map(|(case, own)| Some(format!("_ when {} => typeof({own})", self.recognized(case, is_open)?)));
        let unmarked = iter::zip(cases, &types).find(|(case, _)| case.mark.is_none()).map(|(_, own)| own.as_str());
        let other = unmarked.or(is_open.then_some(JSON)).map_or_else(|| "null".to_owned(), |own| format!("typeof({own})"));
        let selection = quote!(protected override System.Type? Select($JSON value) => $(switch("value", arms, &other)););
        quote! {
            [JsonUnion(TypeClassifier = typeof($(name)Classifier))]
            $union
            $['\n']
            $(block(&quote!($access sealed class $(name)Classifier : Operations.AlternativeClassifier<$name>), [selection]))
            $(for word in words => $['\n']$word)
        }
    }

    fn recognized(self, Case { mark, annotation, .. }: &Case, is_open: bool) -> Option<String> {
        let mark = mark.as_ref()?;
        let record = self.types.resolved(annotation).declared().and_then(|name| self.types.declarations.get(name)?.body.fields());
        let required = record.filter(|_| is_open).into_iter().flatten().filter(|field| field.is_required).map(|field| &field.key).collect_vec();
        let (is_implied, named) = match mark {
            Mark::Types { key: None, .. } => (!required.is_empty(), None),
            Mark::Property(keys) => (keys.iter().all(|key| required.contains(&key)), None),
            Mark::Constant { key, .. } | Mark::Types { key: Some(key), .. } => (false, Some(key)),
        };
        let required = required.into_iter().filter(|key| named != Some(*key)).map(|key| condition(&Mark::Property([key.clone()].into())));
        Some((!is_implied).then(|| condition(mark)).into_iter().chain(required).join(" && "))
    }

    fn converted(self, Head { access, name, .. }: Head<'_>, Union { cases, is_open, .. }: &Union) -> csharp::Tokens {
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
                (None, format!("_ when {condition} => {read}"), format!("case {content} known: writer.Write(known, options); break;"))
            } else {
                let wrapper = format!("public sealed record {label}({content} Value) : {name};");
                (Some(wrapper), format!("_ when {condition} => new {label}({read})"), format!("case {label} known: writer.Write(known.Value, options); break;"))
            }
        });
        let (wrappers, reads, writes): (Vec<_>, Vec<_>, Vec<_>) = cases.multiunzip();
        let other = if *is_open { format!("new {UNRECOGNIZED}(value)") } else { format!("throw new JsonException(\"No case of {name} has this form.\")") };
        let reading = quote!(return $(switch("value", reads, &other)););
        let writing = quote! {
            switch (value)
            {
                $(for write in writes => $write$['\r'])
                $(if *is_open => case $UNRECOGNIZED known: known.Value.WriteTo(writer); break;)
            }
        };
        let wrappers = wrappers.into_iter().flatten().map(|wrapper| quote!($wrapper));
        let unrecognized = is_open.then(|| described(Some("Case that the schema of this version does not name."), format!("public sealed record {UNRECOGNIZED}({JSON} Value) : {name};")));
        let members = iter::once(quote!(private protected $name() { })).chain(wrappers).chain(unrecognized).chain([converter(name, &reading, &writing)]);
        block(&quote!([JsonConverter(typeof($name.Converter))]$['\r']$access abstract record $name), members)
    }

    // --- [RECORDS]

    fn tuple(self, access: &str, name: &str, items: &[Box<Type>]) -> csharp::Tokens {
        let (is_whole, refusal) = (format!("value.HasItems({})", items.len()), literal(&format!("{name} is a list of {}.", items.len())));
        let items = &iter::zip(0_usize.., items).map(|(index, item)| (index, index + 1, self.annotation(item))).collect_vec();
        let parameters = items.iter().map(|(_, number, annotation)| format!("{annotation} Item{number}")).join(", ");
        let read = items.iter().map(|(index, _, annotation)| format!("value[{index}].Read<{annotation}>(options)")).join(", ");
        let writing = quote! {
            writer.WriteStartArray();
            $(for (_, number, _) in items => $(format!("writer.Write(value.Item{number}, options);"))$['\r'])
            writer.WriteEndArray();
        };
        let converter = converter(name, &quote!(return $is_whole ? new($read) : throw new JsonException($refusal);), &writing);
        block(&quote!([JsonConverter(typeof($name.Converter))]$['\r']$access sealed record $name($parameters)), [converter])
    }

    fn record(self, head: Head<'_>, fields: &[Field], others: &Others) -> csharp::Tokens {
        let Head { access, name, is_generic } = head;
        let base = self.base(name);
        let fields = fields.iter().filter(|field| base.is_none_or(|(_, tag)| !tag.contains(&field.key))).collect_vec();
        let names = unique_names(DOTNET_MEMBERS.iter().copied().chain([name]), fields.iter().map(|field| pascal(&field.key)).chain(["Others", "Extension"].map(str::to_owned)));
        let extension = others.typed().and_then(|value| names.last_chunk::<2>().map(|members| (self.annotation(value).to_string(), members)));
        let base = base.map(|(name, _)| Head { access, name, is_generic }.to_string());
        let bases = &base.into_iter().chain(extension.is_some().then(|| "IJsonOnDeserialized".to_owned())).join(", ");
        let heading: csharp::Tokens = quote! {
            $(if matches!(others, Others::Refused) => [JsonUnmappedMemberHandling(JsonUnmappedMemberHandling.Disallow)])
            $access sealed record $(head.to_string())$(if !bases.is_empty() { $[' ']: $bases })
        };
        if fields.is_empty() && extension.is_none() {
            return quote!($heading;);
        }
        let properties = fields.first().map(|_| quote!($(for (field, member) in iter::zip(&fields, &names) join ($['\r']) => $(self.property(field, member)))));
        let others = extension.map(|(value, [typed, raw])| {
            [
                quote!([JsonIgnore] public IReadOnlyDictionary<string, $(&value)> $typed { get => $raw.Read<$(&value)>(); init => $raw = value.Write(); }),
                quote!([JsonInclude, JsonExtensionData] internal Dictionary<string, $JSON> $raw { get; set; } = new();),
                quote!(void IJsonOnDeserialized.OnDeserialized() => _ = $typed;),
            ]
        });
        block(&heading, properties.into_iter().chain(others.into_iter().flatten()))
    }

    fn property(self, field: &Field, member: &str) -> csharp::Tokens {
        let Field { key, description, is_required, is_deprecated, annotation, .. } = field;
        let value = self.annotation(annotation);
        let constant = match &annotation.0 {
            Shape::Constants(values) => values.iter().exactly_one().ok().map(constant),
            Shape::Word { word, .. } => Some(literal(&word.text)),
            _ => None,
        };
        let is_demanded = *is_required && constant.is_none();
        let (condition, declaration) = match constant {
            _ if !is_required => {
                let (condition, annotation) = (self.dialect.optional)(&value, field);
                (condition, format!("{annotation} {member} {{ get; init; }}"))
            }
            Some(constant) => (None, format!("{value} {member} => {constant};")),
            None => (value.is_nullable.then_some("Never"), format!("required {value} {member} {{ get; init; }}")),
        };
        let obsolete = (*is_deprecated && !is_demanded).then(|| "System.Obsolete".to_owned());
        let condition = condition.map(|condition| format!("JsonIgnore(Condition = JsonIgnoreCondition.{condition})"));
        let attributes = obsolete.into_iter().chain([format!("JsonPropertyName({})", literal(key))]).chain(condition).join(", ");
        described(description.as_deref(), format!("[{attributes}] public {declaration}"))
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Dialect {
    words: [&'static str; 4],
    union: fn(Spelling<'_>, Head<'_>, &Union) -> csharp::Tokens,
    derives: fn(&Reading) -> Option<&[String]>,
    optional: fn(&Annotation, &Field) -> (Option<&'static str>, String),
    contracts: fn(Spelling<'_>) -> Vec<Annotation>,
}

impl Dialect {
    pub(crate) const UNIONS: Self = Self {
        words: ["closed", "WordConverter<Words>", ": IWord<Words>", ""],
        union: |spelling, head, union| spelling.classified(head, union),
        derives: |reading| if let Reading::Tag(key) = reading { Some(slice::from_ref(key)) } else { None },
        optional: |value, field| if is_told_apart(field) { (Some("WhenWritingDefault"), format!("Optional<{value}>")) } else { (None, format!("{}?", value.name)) },
        contracts: |spelling| spelling.unseen_contracts(),
    };

    const NESTED: Self = Self {
        words: ["abstract", "Words.Converter", "", include_str!("csharp/Words.cs")],
        union: |spelling, head, union| spelling.converted(head, union),
        derives: |_| Some(&[]),
        optional: |value, _| (Some("WhenWritingNull"), format!("{}?", value.name)),
        contracts: |spelling| spelling.every_contract(),
    };
}

#[derive(Debug, Clone, Copy)]
struct Head<'name> {
    access: &'static str,
    name: &'name str,
    is_generic: bool,
}

impl fmt::Display for Head<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}{}", self.name, if self.is_generic { "<T>" } else { "" }) }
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
        Shape::List { item, .. } | Shape::OneOrMany(item) => Annotation::new(format!("IReadOnlyList<{item}>")),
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

pub(crate) fn block(head: &csharp::Tokens, members: impl IntoIterator<Item = csharp::Tokens>) -> csharp::Tokens {
    quote! {
        $head
        {
            $(for member in members join ($['\n']) => $member)
        }
    }
}

pub(crate) fn described(description: Option<&str>, declaration: impl FormatInto<csharp::Csharp>) -> csharp::Tokens {
    quote!($(description.map(|text| documentation("summary", text)))$['\r']$declaration)
}

pub(crate) fn enumeration(access: &str, name: &str, words: &[Word]) -> csharp::Tokens {
    let members = case_names(DOTNET_MEMBERS.iter().copied().chain([name]), words.iter().map(|word| pascal(&word.text)));
    quote! {
        [JsonConverter(typeof(JsonStringEnumConverter<$name>))]
        $access enum $name
        {
            $(for (word, member) in iter::zip(words, members) join ($['\r']) => $(described(word.description.as_deref(), format!("[JsonStringEnumMemberName({})] {member},", literal(&word.text)))))
        }
    }
}

fn converter(name: &str, reading: &csharp::Tokens, writing: &csharp::Tokens) -> csharp::Tokens {
    let reading = quote!($JSON value = $JSON.ParseValue(ref reader);$['\r']$reading);
    let read = block(&quote!(public override $name Read(ref Utf8JsonReader reader, System.Type type, JsonSerializerOptions options)), [reading]);
    let write = block(&quote!(public override void Write(Utf8JsonWriter writer, $name value, JsonSerializerOptions options)), [writing.clone()]);
    block(&quote!(internal sealed class Converter : JsonConverter<$name>), [read, write])
}

fn switch(subject: &str, arms: impl IntoIterator<Item = String>, other: &str) -> csharp::Tokens {
    quote! {
        $subject switch
        {
            $(for arm in arms => $arm,$['\r'])
            _ => $other,
        }
    }
}

fn tagged(head: Head<'_>, key: &str, cases: &[Case], is_open: bool) -> csharp::Tokens {
    let Head { access, name, is_generic } = head;
    let parameters = if is_generic { "<>" } else { "" };
    let derived = cases.iter().filter_map(|Case { label, annotation, .. }| Some(format!("[JsonDerivedType(typeof({}{parameters}), {})]", annotation.declared()?, literal(label))));
    let classifier = if is_open { format!(", TypeClassifier = typeof(Operations.CaseClassifier<{name}>)") } else { String::new() };
    let fields = quote!([JsonExtensionData] public IDictionary<string, $JSON> Fields { get; set; } = new Dictionary<string, $JSON>(););
    let unrecognized = is_open.then(|| block(&quote!($access sealed record $name$UNRECOGNIZED : $name), [fields]));
    quote! {
        [JsonPolymorphic(TypeDiscriminatorPropertyName = $(literal(key))$classifier)]
        $(for case in derived.chain(is_open.then(|| format!("[JsonDerivedType(typeof({name}{UNRECOGNIZED}))]"))) => $case$['\r'])
        $access closed record $(head.to_string());
        $['\n']
        $unrecognized
    }
}

// --- [CONDITIONS]

fn condition(mark: &Mark) -> String {
    let is_typed = |value: &str, types: &JsonTypeSet| types.iter().map(|word| is_type(value, word)).join(" || ");
    match mark {
        Mark::Constant { key, values } => format!("value.Constant({}) is {}", literal(key), values.iter().map(constant).join(" or ")),
        Mark::Property(keys) => format!("value.Has({})", keys.iter().map(|key| literal(key)).join(", ")),
        Mark::Types { key: Some(key), types } => format!("value.ValueKind is JsonValueKind.Object && value.TryGetProperty({}, out var part) && ({})", literal(key), is_typed("part", types)),
        Mark::Types { key: None, types } => is_typed("value", types),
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

// --- [NAMES]

pub fn identifier(name: String) -> String {
    const KEYWORDS: &str = "abstract as base bool break byte case catch char checked class const continue decimal default delegate do double else enum event explicit extern false finally fixed float \
        for foreach goto if implicit in int interface internal is lock long namespace new null object operator out override params private protected public readonly ref return sbyte sealed short \
        sizeof stackalloc static string struct switch this throw true try typeof uint ulong unchecked unsafe ushort using virtual void volatile while";
    match name {
        name if KEYWORDS.split(' ').any(|word| word == name) => format!("@{name}"),
        name if name.starts_with(char::is_alphabetic) => name,
        name => format!("_{name}"),
    }
}

// --- [TEXT]

pub fn literal(text: &str) -> String { format!("\"{}\"", escaped(text)) }

pub fn documentation(tag: &str, text: &str) -> String {
    let text = text.split_whitespace().join(" ").replace('&', "&amp;").replace('<', "&lt;");
    let parts = iter::zip(text.split('`'), [false, true].into_iter().cycle()).filter(|(part, _)| !part.is_empty());
    let text = parts.map(|(part, is_code)| if is_code { format!("<c>{part}</c>") } else { part.to_owned() }).collect::<String>();
    format!("/// <{tag}>{text}</{}>", tag.split(' ').next().unwrap_or(tag))
}

fn escaped(text: &str) -> String {
    let quoted = Value::from(text).to_string();
    let content = quoted.strip_prefix('"').and_then(|content| content.strip_suffix('"')).unwrap_or_default();
    ['\u{85}', '\u{2028}', '\u{2029}'].into_iter().fold(content.to_owned(), |content, separator| content.replace(separator, &format!("\\u{:04x}", u32::from(separator))))
}
