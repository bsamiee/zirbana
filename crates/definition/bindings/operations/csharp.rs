use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use heck::{ToLowerCamelCase, ToSnakeCase, ToUpperCamelCase};
use itertools::Itertools;
use serde_json::Value;

use crate::csharp::{Spelling, members, summary};
use crate::declarations::{Body, Case, Catalog, Declaration, Field, Form, Presence, Type, Usage, quoted};
use crate::schema::{Width, Word};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RESERVED: &[&str] = &[
    "AlternativeClassifier",
    "CaseClassifier",
    "Engine",
    "Guid",
    "IReadOnlyDictionary",
    "IReadOnlyList",
    "IWord",
    "JsonDocument",
    "JsonElement",
    "JsonException",
    "JsonSerializer",
    "JsonSerializerContext",
    "JsonValueKind",
    "Operation",
    "OperationJson",
    "Optional",
    "Requests",
    "System",
    "Type",
    "Utf8JsonReader",
    "Utf8JsonWriter",
    "WordConverter",
];

const OPTIONS: &str = "AllowOutOfOrderMetadataProperties = true, GenerationMode = JsonSourceGenerationMode.Metadata, DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull, \
    RespectNullableAnnotations = true, MaxDepth = int.MaxValue";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Renderer<'catalog, 'schema> {
    spelling: Spelling<'catalog, 'schema>,
    is_snake_case: bool,
}

impl<'catalog, 'schema> Renderer<'catalog, 'schema> {
    fn new(catalog: &'catalog Catalog<'schema>) -> Self {
        let mut names = catalog.declarations.values().filter_map(|own| own.body.fields()).flatten().map(|field| field.name);
        Self { spelling: Spelling { catalog, usage: Usage::Report }, is_snake_case: names.any(|name| name.contains('_')) }
    }

    fn declare(&self, access: &str, name: &str, Declaration { description, body, .. }: &Declaration<'_>) -> Option<String> {
        let catalog = self.spelling.catalog;
        let target = self.spelling.annotation(&Type(Form::Declared(name.to_owned())));
        let declared = match (body, catalog.tag(name)) {
            _ if catalog.alias(name).is_some() => return None,
            (Body::Words(words), _) if catalog.is_reported(name) => open_words(access, name, words),
            (Body::Words(words), _) => {
                let rows = iter::zip(words, members(name, words.iter().map(|word| word.text.as_str())));
                let rows = rows.map(|(word, (text, member))| format!("{}    [JsonStringEnumMemberName({})] {member},", summary("    ", word.description), quoted(text))).join("\n");
                format!("[JsonConverter(typeof(JsonStringEnumConverter<{name}>))]\n{access} enum {name}\n{{\n{rows}\n}}")
            }
            (Body::Union(_), Some((key, tags))) => self.tagged(access, name, &target, key, &tags),
            (Body::Union(cases), None) => self.union(access, name, &target, cases),
            (Body::Record(fields), _) => self.record(access, name, &target, fields),
            (Body::Alias(_) | Body::Expression(_) | Body::Tree(_), _) => return None,
        };
        Some(format!("{}{declared}", summary("", *description)))
    }

    // --- [CASES]

    fn tagged(&self, access: &str, name: &str, target: &str, key: &str, tags: &BTreeMap<&str, &str>) -> String {
        let is_generic = self.spelling.catalog.is_parameterized(name);
        let generic = if is_generic { "<>" } else { "" };
        let attributes = tags.iter().map(|(case, tag)| format!("[JsonDerivedType(typeof({case}{generic}), {})]\n", quoted(tag))).join("");
        let key = quoted(key);
        if is_generic || !self.spelling.catalog.is_reported(name) {
            return format!("[JsonPolymorphic(TypeDiscriminatorPropertyName = {key})]\n{attributes}{access} closed record {target};");
        }
        format!(
            "[JsonPolymorphic(TypeDiscriminatorPropertyName = {key}, TypeClassifier = typeof(CaseClassifier<{name}>))]\n{attributes}[JsonDerivedType(typeof({name}Unrecognized))]\
                \n{access} closed record {target};\n\n{access} sealed record {name}Unrecognized : {name}\n{{\
                \n    [JsonExtensionData] public IDictionary<string, JsonElement> Fields {{ get; set; }} = new Dictionary<string, JsonElement>();\n}}"
        )
    }

    fn union(&self, access: &str, name: &str, target: &str, cases: &[Case<'_>]) -> String {
        let is_generic = self.spelling.catalog.is_parameterized(name);
        let is_open = self.spelling.catalog.is_reported(name) && !is_generic && !cases.iter().any(|case| matches!(case.value.0, Form::Json));
        let types = cases.iter().map(|case| self.spelling.annotation(&case.value)).chain(is_open.then(|| "JsonElement".to_owned())).unique().join(", ");
        let declared = format!("{access} union {target}({types});");
        let tokens = cases.iter().map(|case| self.token(&case.value)).collect::<Option<Vec<_>>>();
        if is_generic || !is_open && tokens.is_some_and(|tokens| tokens.into_iter().all_unique()) {
            return declared;
        }
        let keys = |case: &Case<'_>| {
            let fields = case.value.declared().and_then(|name| self.spelling.catalog.body(name)).and_then(Body::fields)?;
            Some(fields.iter().filter(|field| field.is_required()).map(|field| field.name).collect::<BTreeSet<_>>())
        };
        let has_equal_keys = !cases.iter().filter_map(keys).all_unique();
        let has_text = cases.iter().any(|case| self.spelling.catalog.is_text(&case.value));
        let arms = cases
            .iter()
            .sorted_by_key(|case| matches!(case.value.0, Form::Map(_) | Form::Json))
            .map(|case| format!("        _ when {} => typeof({}),\n", self.accepts(&case.value, is_open && !has_text, has_equal_keys), self.spelling.type_name(&case.value)));
        let otherwise = if is_open { "typeof(JsonElement)" } else { "null" };
        format!(
            "[JsonUnion(TypeClassifier = typeof({name}Classifier))]\n{declared}\n\n{access} sealed class {name}Classifier : AlternativeClassifier<{name}>\
                \n{{\n    protected override Type? Select(JsonElement value) => value switch\n    {{\n{}        _ => {otherwise},\n    }};\n}}",
            arms.collect::<String>()
        )
    }

    fn token(&self, value: &Type) -> Option<&'static str> {
        match &self.spelling.catalog.resolved(value).0 {
            Form::Null | Form::Literal(Value::Null) => Some("Null"),
            Form::Boolean | Form::Literal(Value::Bool(_)) => Some("True"),
            Form::Number | Form::Integer(_) | Form::Literal(Value::Number(_)) => Some("Number"),
            Form::Text | Form::Uuid | Form::Microseconds | Form::Literal(_) => Some("String"),
            Form::List { .. } | Form::Tuple(_) => Some("Array"),
            Form::Map(_) => Some("Object"),
            Form::Declared(name) | Form::Applied { name, .. } => self.spelling.catalog.body(name)?.fields().map(|_| "Object"),
            _ => None,
        }
    }

    fn accepts(&self, value: &Type, admits_any_word: bool, compares_kinds: bool) -> String {
        let token = |token: &str| format!("value.ValueKind == JsonValueKind.{token}");
        let value = self.spelling.catalog.resolved(value);
        let body = value.declared().and_then(|name| self.spelling.catalog.body(name));
        match (&value.0, body) {
            (_, Some(Body::Record(fields))) => {
                let properties = fields.iter().filter(|field| field.is_required()).map(|field| match &field.value.0 {
                    Form::Literal(word) => format!("HasMember(value, {}, {})", quoted(field.name), quoted(&word.to_string())),
                    _ if compares_kinds && let Some(kind) = self.token(&field.value) => format!("HasKind(value, {}, JsonValueKind.{kind})", quoted(field.name)),
                    _ => format!("value.TryGetProperty({}, out _)", quoted(field.name)),
                });
                iter::once(token("Object")).chain(properties).join(" && ")
            }
            (_, Some(Body::Words(_))) if admits_any_word => token("String"),
            (_, Some(Body::Words(words))) => format!("{} && ({})", token("String"), words.iter().map(|word| format!("value.ValueEquals({})", quoted(&word.text))).join(" || ")),
            (_, Some(Body::Union(cases))) => format!("({})", cases.iter().map(|case| self.accepts(&case.value, admits_any_word, compares_kinds)).join(" || ")),
            (Form::Boolean, _) => "value.ValueKind is JsonValueKind.True or JsonValueKind.False".to_owned(),
            (Form::Integer(Width { unsigned, wide }), _) => format!("{} && value.TryGet{}Int{}(out _)", token("Number"), if *unsigned { "U" } else { "" }, if *wide { 64 } else { 32 }),
            (Form::Uuid, _) if !self.spelling.catalog.is_closed() => format!("{} && value.TryGetGuid(out _)", token("String")),
            (Form::Literal(Value::String(word)), _) => format!("{} && value.ValueEquals({})", token("String"), quoted(word)),
            (Form::Literal(word), _) => format!("value.GetRawText() == {}", quoted(&word.to_string())),
            (Form::Nullable(item), _) => format!("({} || {})", token("Null"), self.accepts(item, admits_any_word, compares_kinds)),
            _ => self.token(value).map_or_else(|| "value.ValueKind != JsonValueKind.Undefined".to_owned(), token),
        }
    }

    // --- [RECORDS]

    fn record(&self, access: &str, name: &str, target: &str, fields: &[Field<'_>]) -> String {
        let catalog = self.spelling.catalog;
        let parent = catalog.declarations.keys().find_map(|parent| catalog.tag(parent).filter(|(_, tags)| tags.contains_key(name)).map(|(key, _)| (parent, key)));
        let base = parent.map_or_else(String::new, |(parent, _)| format!(" : {}", self.spelling.annotation(&Type(Form::Declared(parent.clone())))));
        let written = fields.iter().filter(|field| parent.is_none_or(|(_, key)| field.name != key)).collect::<Vec<_>>();
        let properties = iter::zip(&written, members(name, written.iter().map(|field| field.name))).map(|(field, (_, member))| {
            let shape = self.spelling.annotation(&field.value);
            let is_spelled_alike =
                if self.is_snake_case { member.to_snake_case() == field.name && !field.name.contains(|digit: char| digit.is_ascii_digit()) } else { member.to_lower_camel_case() == field.name };
            let rename = if is_spelled_alike { String::new() } else { format!("[JsonPropertyName({})] ", quoted(field.name)) };
            let (attributes, modifier, shape) = match (&field.value.0, field.presence) {
                (Form::Literal(_), _) | (Form::Nullable(_) | Form::Null, Presence::Optional) => ("", "", shape),
                (_, Presence::ExplicitNull) => ("[JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingDefault)] ", "", format!("Optional<{shape}>")),
                (Form::Nullable(_) | Form::Null, Presence::Required) => ("[JsonIgnore(Condition = JsonIgnoreCondition.Never)] ", "required ", shape),
                (_, Presence::Required) => ("", "required ", shape),
                (_, Presence::Optional) => ("", "", format!("{shape}?")),
            };
            let accessor = if let Form::Literal(value) = &field.value.0 { format!("=> {value};") } else { "{ get; init; }".to_owned() };
            format!("{}    {rename}{attributes}public {modifier}{shape} {member} {accessor}", summary("    ", field.description))
        });
        let properties = properties.collect::<Vec<_>>().join("\n");
        let body = if properties.is_empty() { ";".to_owned() } else { format!("\n{{\n{properties}\n}}") };
        format!("{access} sealed record {target}{base}{body}")
    }

    // --- [CONTEXT]

    fn context(&self, name: &str, serialized: &BTreeSet<String>, constants: &str) -> String {
        let policy = if self.is_snake_case { "SnakeCaseLower" } else { "CamelCase" };
        let has_durations = self.spelling.catalog.declarations.values().flat_map(|own| own.body.types()).flat_map(Type::nested).any(|value| matches!(value.0, Form::Microseconds));
        let converters = if has_durations { ", Converters = [typeof(MicrosecondsConverter)]" } else { "" };
        let types = serialized.iter().map(|own| format!("[JsonSerializable(typeof({own}))]\n")).join("");
        let options = format!("[JsonSourceGenerationOptions(PropertyNamingPolicy = JsonKnownNamingPolicy.{policy}, {OPTIONS}{converters})]");
        format!("{options}\n{types}internal sealed partial class {name} : JsonSerializerContext{constants}")
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn operations(catalog: &Catalog<'_>, operations: &BTreeMap<&str, (Type, Type)>, progress_prefix: &str) -> String {
    let renderer = Renderer::new(catalog);
    let spelling = renderer.spelling;
    let declarations = catalog.declarations.iter().filter_map(|(name, own)| renderer.declare("public", name, own));
    let requests = operations.iter().map(|(name, (input, output))| {
        format!("    public static Operation<{}, {}> {} {{ get; }} = new({});", spelling.annotation(input), spelling.annotation(output), name.to_upper_camel_case(), quoted(name))
    });
    let requests = format!("public static class Requests\n{{\n{}\n}}", requests.format("\n"));
    let stated = operations.values().flat_map(|(input, output)| [input, output]).chain(catalog.declarations.values().flat_map(|own| own.body.types()));
    let tuples = stated.flat_map(Type::nested).filter_map(|value| if let Form::Tuple(items) = &value.0 { Some(items) } else { None }).collect::<Vec<_>>();
    let converters = tuples.iter().map(|items| items.len()).unique().sorted().map(tuple);
    let suggested = "OperationResult<JsonElement>".to_owned();
    let roots = operations.values().flat_map(|(input, output)| [spelling.type_name(input), format!("OperationResult<{}>", spelling.type_name(output))]);
    let explicit = catalog.declarations.values().filter_map(|own| own.body.fields()).flatten().filter(|field| field.presence == Presence::ExplicitNull).map(|field| &field.value);
    let adapted = tuples.iter().flat_map(|items| items.iter().map(|item| &**item)).chain(explicit).map(|value| spelling.type_name(value));
    let serialized = roots.chain(adapted).chain(["Progress".to_owned(), suggested]).collect::<BTreeSet<_>>();
    let context = renderer.context("OperationJson", &serialized, &format!("\n{{\n    internal const string ProgressPrefix = {};\n}}", quoted(progress_prefix)));
    let written = declarations.chain(converters).chain([requests, context]).join("\n\n");
    format!(
        "// <auto-generated/>\n// Inputs, results and progress of engine operations, written by `cargo xtask generate` from their Rust types.\n#nullable enable\
            \n\nusing System.Text.Json;\nusing System.Text.Json.Serialization;\n\nnamespace Zirbana.Operations;\n\n{written}\n"
    )
}

pub(super) fn protocol(catalog: &Catalog<'_>, roots: &[Type], published: &[&str], header: &str, identity: &str) -> String {
    let renderer = Renderer::new(catalog);
    let (outer, inner): (Vec<_>, Vec<_>) = catalog.declarations.iter().partition(|(name, _)| published.contains(&name.as_str()));
    let outer = outer.into_iter().filter_map(|(name, own)| renderer.declare("public", name, own));
    let inner = inner.into_iter().filter_map(|(name, own)| renderer.declare("internal", name, own));
    let context = renderer.context("Json", &roots.iter().map(|root| renderer.spelling.type_name(root)).collect(), ";");
    let spoken = format!("internal const string Spoken = {};", quoted(identity));
    let nested = iter::once(spoken).chain(inner).chain([context]).join("\n\n");
    let nested = nested.lines().map(|line| if line.is_empty() { String::new() } else { format!("    {line}") }).join("\n");
    let written = outer.chain([format!("internal static partial class Protocol\n{{\n{nested}\n}}")]).join("\n\n");
    format!("// <auto-generated/>\n// {header}\n#nullable enable\n\nusing System.Text.Json;\nusing System.Text.Json.Serialization;\nusing Zirbana.Operations;\n\nnamespace Zirbana;\n\n{written}\n")
}

fn open_words(access: &str, name: &str, words: &[Word<'_>]) -> String {
    let texts = ["parse", "unrecognized", "word"].into_iter().chain(words.iter().map(|word| word.text.as_str()));
    let named = members(name, texts).into_iter().skip(3).collect::<Vec<_>>();
    let arms = named.iter().map(|(text, member)| format!("        {} => new {member}(),\n", quoted(text))).join("");
    let cases = iter::zip(words, &named).map(|(word, (text, member))| format!("{}    public sealed record {member}() : {name}({});\n\n", summary("    ", word.description), quoted(text)));
    format!(
        "[JsonConverter(typeof(WordConverter<{name}>))]\n{access} closed record {name} : IWord<{name}>\n{{\n    private {name}(string word) => Word = word;\n\n    public string Word {{ get; }}\
            \n\n    public static {name} Parse(string word) => word switch\n    {{\n{arms}        _ => new Unrecognized(word),\n    }};\
            \n\n    public sealed override string ToString() => Word;\n\n{}    public sealed record Unrecognized(string Word) : {name}(Word);\n}}",
        cases.collect::<String>()
    )
}

fn tuple(arity: usize) -> String {
    let listed = |item: &dyn Fn(usize) -> String, separator: &str| (1..=arity).map(item).join(separator);
    let types = listed(&|index| format!("T{index}"), ", ");
    let parameters = listed(&|index| format!("T{index} Item{index}"), ", ");
    let items = listed(&|index| format!("item{index}"), ", ");
    let read = listed(&|index| format!("        reader.Read();\n        T{index} item{index} = JsonSerializer.Deserialize(ref reader, options.GetTypeInfo<T{index}>())!;\n"), "");
    let write = listed(&|index| format!("        JsonSerializer.Serialize(writer, value.Item{index}, options.GetTypeInfo<T{index}>());\n"), "");
    let (generic, declared) = (",".repeat(arity.saturating_sub(1)), format!("Tuple{arity}<{types}>"));
    format!(
        "[JsonConverter(typeof(Tuple{arity}Converter<{generic}>))]\npublic sealed record {declared}({parameters});\
            \n\npublic sealed class Tuple{arity}Converter<{types}> : JsonConverter<{declared}>\n{{\
            \n    public override {declared} Read(ref Utf8JsonReader reader, Type typeToConvert, JsonSerializerOptions options)\
            \n    {{\n        if (reader.TokenType != JsonTokenType.StartArray) throw new JsonException();\n{read}        reader.Read();\
            \n        return reader.TokenType == JsonTokenType.EndArray ? new({items}) : throw new JsonException();\n    }}\
            \n\n    public override void Write(Utf8JsonWriter writer, {declared} value, JsonSerializerOptions options)\
            \n    {{\n        writer.WriteStartArray();\n{write}        writer.WriteEndArray();\n    }}\n}}"
    )
}
