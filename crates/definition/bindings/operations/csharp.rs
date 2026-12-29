use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use heck::{ToLowerCamelCase, ToUpperCamelCase};
use itertools::Itertools;
use serde_json::Value;

use super::{Catalog, Declaration, Field, Presence, Shape, quoted, unique};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RESERVED: &[&str] = &[
    "AlternativeClassifier",
    "Engine",
    "Guid",
    "IReadOnlyDictionary",
    "IReadOnlyList",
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
];

// --- [TYPES] ---------------------------------------------------------------------------

struct Syntax<'catalog> {
    catalog: &'catalog Catalog<'catalog>,
    variants: BTreeMap<&'catalog str, (&'catalog str, &'catalog str, &'catalog str)>,
}

impl<'catalog> Syntax<'catalog> {
    fn new(catalog: &'catalog Catalog<'catalog>) -> Self {
        let variants = catalog
            .declarations
            .iter()
            .flat_map(|(name, body)| {
                let discriminator = match body {
                    Declaration::Union(options) => tagged(catalog, options),
                    _ => None,
                };
                discriminator.into_iter().flat_map(move |(field, cases)| cases.into_iter().map(move |(variant, tag)| (variant, (name.as_str(), field, tag))))
            })
            .collect();
        Self { catalog, variants }
    }

    fn sole(&self, name: &str) -> Option<&'catalog Shape> {
        match self.catalog.declarations.get(name)? {
            Declaration::Union(options) => {
                let is_plain = options.iter().flat_map(Shape::nested).all(|shape| !matches!(shape, Shape::Reference(_) | Shape::Applied(..) | Shape::Parameter));
                options.first().filter(|_| is_plain && options.iter().map(|option| self.type_name(option)).all_equal())
            }
            Declaration::Record(_) | Declaration::Words(_) => None,
        }
    }

    fn annotation(&self, shape: &Shape) -> String { self.shape(shape, "?") }

    fn type_name(&self, shape: &Shape) -> String { self.shape(shape, "") }

    fn shape(&self, shape: &Shape, nullable_reference: &str) -> String {
        let nested = |item: &Shape| self.shape(item, nullable_reference);
        match shape {
            Shape::Json => "JsonElement".to_owned(),
            Shape::Null => "JsonElement?".to_owned(),
            Shape::Boolean | Shape::Literal(Value::Bool(_)) => "bool".to_owned(),
            Shape::Integer { unsigned, wide } => format!("{}{}", if *unsigned { "u" } else { "" }, if *wide { "long" } else { "int" }),
            Shape::Number | Shape::Literal(Value::Number(_)) => "double".to_owned(),
            Shape::String | Shape::Literal(_) => "string".to_owned(),
            Shape::Guid => "Guid".to_owned(),
            Shape::Parameter => "T".to_owned(),
            Shape::Reference(name) => self.sole(name).map_or_else(|| self.catalog.named(name, "<T>"), nested),
            Shape::Applied(name, item) => format!("{name}<{}>", nested(item)),
            Shape::Nullable(item) => format!("{}{}", nested(item), if self.is_value_type(item) { "?" } else { nullable_reference }),
            Shape::List(item) => format!("IReadOnlyList<{}>", nested(item)),
            Shape::Map(item) => format!("IReadOnlyDictionary<string, {}>", nested(item)),
            Shape::Tuple(items) => format!("Tuple{}<{}>", items.len(), items.iter().map(nested).join(", ")),
        }
    }

    fn is_value_type(&self, shape: &Shape) -> bool {
        match shape {
            Shape::Reference(name) if let Some(sole) = self.sole(name) => self.is_value_type(sole),
            Shape::Reference(name) => matches!(self.catalog.declarations.get(name), Some(Declaration::Words(_) | Declaration::Union(_))) && !self.variants.values().any(|(parent, ..)| *parent == name),
            Shape::Json | Shape::Null | Shape::Boolean | Shape::Integer { .. } | Shape::Number | Shape::Guid | Shape::Literal(Value::Bool(_) | Value::Number(_)) => true,
            Shape::String | Shape::Literal(_) | Shape::Parameter | Shape::Nullable(_) | Shape::List(_) | Shape::Tuple(_) | Shape::Map(_) | Shape::Applied(..) => false,
        }
    }

    fn declare(&self, name: &str, body: &Declaration) -> String {
        let target = self.catalog.named(name, "<T>");
        match body {
            Declaration::Words(words) => {
                let mut names = BTreeSet::from([name.to_owned()]);
                let fields = words.iter().map(|value| format!("    [JsonStringEnumMemberName({})] {},", quoted(value), unique(&mut names, value))).format("\n");
                format!("[JsonConverter(typeof(JsonStringEnumConverter<{name}>))]\npublic enum {name}\n{{\n{fields}\n}}")
            }
            Declaration::Union(options) => {
                let cases = self.variants.iter().filter(|(_, (parent, ..))| *parent == name).collect_vec();
                match cases.first() {
                    Some((_, (_, key, _))) => {
                        let generic = self.catalog.parameterized.get(name).map_or("", |_| "<>");
                        let attributes = cases.iter().map(|(variant, (_, _, tag))| format!("[JsonDerivedType(typeof({variant}{generic}), {})]", quoted(tag))).format("\n");
                        format!("[JsonPolymorphic(TypeDiscriminatorPropertyName = {})]\n{attributes}\npublic closed record {target};", quoted(key))
                    }
                    None => self.union(name, &target, options),
                }
            }
            Declaration::Record(fields) => self.record(name, &target, fields),
        }
    }

    fn union(&self, name: &str, target: &str, cases: &[Shape]) -> String {
        let types = cases.iter().map(|option| self.annotation(option)).unique().format(", ");
        let declared = format!("public union {target}({types});");
        if target != name || cases.iter().map(|shape| self.token(shape)).collect::<Option<Vec<_>>>().is_some_and(|tokens| tokens.into_iter().all_unique()) {
            declared
        } else {
            let classifier = format!("{name}Classifier");
            let arms = cases
                .iter()
                .sorted_by_key(|shape| matches!(shape, Shape::Map(_) | Shape::Json))
                .map(|shape| format!("        _ when {} => typeof({}),", self.accepts(shape), self.type_name(shape)))
                .format("\n");
            format!(
                "[JsonUnion(TypeClassifier = typeof({classifier}))]\n{declared}\n\npublic sealed class {classifier} : AlternativeClassifier<{name}>\
                    \n{{\n    protected override Type? Select(JsonElement value) => value switch\n    {{\n{arms}\n        _ => null,\n    }};\n}}"
            )
        }
    }

    fn token(&self, shape: &Shape) -> Option<&'static str> {
        match shape {
            Shape::Json | Shape::Parameter | Shape::Nullable(_) => None,
            Shape::Null | Shape::Literal(Value::Null) => Some("Null"),
            Shape::Boolean | Shape::Literal(Value::Bool(_)) => Some("Boolean"),
            Shape::Number | Shape::Integer { .. } | Shape::Literal(Value::Number(_)) => Some("Number"),
            Shape::String | Shape::Guid | Shape::Literal(_) => Some("String"),
            Shape::List(_) | Shape::Tuple(_) => Some("Array"),
            Shape::Map(_) => Some("Object"),
            Shape::Reference(name) if let Some(sole) = self.sole(name) => self.token(sole),
            Shape::Reference(name) | Shape::Applied(name, _) => match self.catalog.declarations.get(name)? {
                Declaration::Record(_) if !self.variants.contains_key(name.as_str()) => Some("Object"),
                Declaration::Words(_) | Declaration::Record(_) | Declaration::Union(_) => None,
            },
        }
    }

    fn accepts(&self, shape: &Shape) -> String {
        let token = |token| format!("value.ValueKind == JsonValueKind.{token}");
        match shape {
            Shape::Reference(name) | Shape::Applied(name, _) => match &self.catalog.declarations[name] {
                Declaration::Record(fields) => {
                    let properties = fields.iter().filter(|field| field.presence == Presence::Required).map(|field| match &field.shape {
                        Shape::Literal(value) => format!("HasMember(value, {}, {})", quoted(&field.name), quoted(&value.to_string())),
                        _ => format!("value.TryGetProperty({}, out _)", quoted(&field.name)),
                    });
                    iter::once(token("Object")).chain(properties).join(" && ")
                }
                Declaration::Words(words) => format!("({} && ({}))", token("String"), words.iter().map(|word| format!("value.ValueEquals({})", quoted(word))).join(" || ")),
                Declaration::Union(cases) => format!("({})", cases.iter().map(|case| self.accepts(case)).join(" || ")),
            },
            Shape::Boolean => "(value.ValueKind is JsonValueKind.True or JsonValueKind.False)".to_owned(),
            Shape::Integer { unsigned, wide } => format!("{} && value.TryGet{}Int{}(out _)", token("Number"), if *unsigned { "U" } else { "" }, if *wide { 64 } else { 32 }),
            Shape::Guid => format!("{} && value.TryGetGuid(out _)", token("String")),
            Shape::Literal(Value::String(word)) => format!("{} && value.ValueEquals({})", token("String"), quoted(word)),
            Shape::Literal(value) => format!("value.GetRawText() == {}", quoted(&value.to_string())),
            Shape::Nullable(item) => format!("({} || {})", token("Null"), self.accepts(item)),
            _ => self.token(shape).map_or_else(|| "value.ValueKind != JsonValueKind.Undefined".to_owned(), token),
        }
    }

    fn record(&self, name: &str, target: &str, fields: &[Field]) -> String {
        let variant = self.variants.get(name);
        let parent = variant.map_or_else(String::new, |(parent, ..)| format!(" : {}", self.catalog.named(parent, "<T>")));
        let mut names = [name, "Clone", "Deconstruct", "EqualityContract", "Equals", "GetHashCode", "GetType", "MemberwiseClone", "PrintMembers", "ReferenceEquals", "ToString"]
            .into_iter()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        let properties = fields
            .iter()
            .filter(|field| variant.is_none_or(|(_, key, _)| field.name != *key))
            .map(|field| {
                let member = unique(&mut names, &field.name);
                let shape = self.annotation(&field.shape);
                let rename = if member.to_lower_camel_case() == field.name { String::new() } else { format!("[JsonPropertyName({})] ", quoted(&field.name)) };
                let (attributes, modifier, shape) = match (&field.shape, field.presence) {
                    (Shape::Literal(_), _) | (Shape::Nullable(_) | Shape::Null, Presence::Optional) => ("", "", shape),
                    (_, Presence::ExplicitNull) => ("[JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingDefault)] ", "", format!("Optional<{shape}>")),
                    (Shape::Nullable(_) | Shape::Null, Presence::Required) => ("[JsonIgnore(Condition = JsonIgnoreCondition.Never)] ", "required ", shape),
                    (_, Presence::Required) => ("", "required ", shape),
                    (_, Presence::Optional) => ("", "", format!("{shape}?")),
                };
                let accessor = match &field.shape {
                    Shape::Literal(value) => format!("=> {value};"),
                    _ => "{ get; init; }".to_owned(),
                };
                format!("    {rename}{attributes}public {modifier}{shape} {member} {accessor}")
            })
            .join("\n");
        match properties.as_str() {
            "" => format!("public sealed record {target}{parent};"),
            body => format!("public sealed record {target}{parent}\n{{\n{body}\n}}"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn render(catalog: &Catalog<'_>) -> String {
    let syntax = Syntax::new(catalog);
    let declarations = catalog.declarations.iter().filter(|(name, _)| syntax.sole(name).is_none()).map(|(name, body)| syntax.declare(name, body)).format("\n\n");
    let operations = catalog
        .operations
        .iter()
        .map(|(name, (input, output))| {
            format!("    public static Operation<{}, {}> {} {{ get; }} = new({});", syntax.annotation(input), syntax.annotation(output), name.to_upper_camel_case(), quoted(name))
        })
        .format("\n");
    let roots = catalog.operations.values().flat_map(|(input, output)| [input, output]).flat_map(Shape::nested);
    let tuples = catalog
        .declarations
        .values()
        .flat_map(Declaration::shapes)
        .chain(roots)
        .filter_map(|shape| match shape {
            Shape::Tuple(parts) => Some(parts),
            _ => None,
        })
        .collect_vec();
    let tuple_types = tuples.iter().map(|parts| parts.len()).unique().sorted().map(tuple).format("\n\n");
    let metadata = catalog.operations.values().flat_map(|(input, output)| [syntax.type_name(input), format!("OperationResult<{}>", syntax.type_name(output))]);
    let explicit = catalog.declarations.values().filter_map(Declaration::fields).flatten().filter(|field| field.presence == Presence::ExplicitNull).map(|field| &field.shape);
    let adapted = tuples.iter().flat_map(|parts| parts.iter()).chain(explicit).map(|shape| syntax.type_name(shape));
    let serializers = metadata.chain(adapted).chain(["Progress".to_owned()]).sorted().dedup().map(|name| format!("[JsonSerializable(typeof({name}))]")).format("\n");
    let prefix = quoted(catalog.progress_prefix);
    format!(
        "// <auto-generated/>\n// Inputs, results and progress of engine operations, written by `cargo xtask generate` from their Rust types.\n#nullable enable\
            \n\nusing System.Text.Json;\nusing System.Text.Json.Serialization;\n\nnamespace Zirbana.Operations;\
            \n\n{declarations}\n\n{tuple_types}\n\npublic static class Requests\n{{\n{operations}\n}}\
            \n\n[JsonSourceGenerationOptions(AllowOutOfOrderMetadataProperties = true, GenerationMode = JsonSourceGenerationMode.Metadata, \
            PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase, DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull, RespectNullableAnnotations = true)]\
            \n{serializers}\ninternal sealed partial class OperationJson : JsonSerializerContext\n{{\n    internal const string ProgressPrefix = {prefix};\n}}\n"
    )
}

fn tagged<'catalog>(catalog: &'catalog Catalog<'_>, options: &'catalog [Shape]) -> Option<(&'catalog str, BTreeMap<&'catalog str, &'catalog str>)> {
    fn tag(field: &Field) -> Option<(&str, &str)> {
        match (&field.shape, field.presence) {
            (Shape::Literal(Value::String(value)), Presence::Required) => Some((&field.name, value)),
            _ => None,
        }
    }
    let records = options
        .iter()
        .map(|alternative| match alternative {
            Shape::Reference(name) => catalog.declarations.get(name)?.fields().map(|fields| (name.as_str(), fields)),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    records.first()?.1.iter().filter_map(tag).find_map(|(key, _)| {
        let cases = records.iter().map(|&(name, fields)| fields.iter().filter_map(tag).find(|&(field, _)| field == key).map(|(_, value)| (name, value))).collect::<Option<BTreeMap<_, _>>>()?;
        cases.values().all_unique().then_some((key, cases))
    })
}

fn tuple(arity: usize) -> String {
    let types = (1..=arity).map(|index| format!("T{index}")).join(", ");
    let parameters = (1..=arity).map(|index| format!("T{index} Item{index}")).join(", ");
    let generic = iter::repeat_n(",", arity.saturating_sub(1)).join("");
    let tuple = format!("Tuple{arity}<{types}>");
    let converter = format!("Tuple{arity}Converter<{types}>");
    let read = (1..=arity).map(|index| format!("        reader.Read();\n        T{index} item{index} = JsonSerializer.Deserialize(ref reader, options.GetTypeInfo<T{index}>())!;")).format("\n");
    let items = (1..=arity).map(|index| format!("item{index}")).format(", ");
    let write = (1..=arity).map(|index| format!("        JsonSerializer.Serialize(writer, value.Item{index}, options.GetTypeInfo<T{index}>());")).format("\n");
    format!(
        "[JsonConverter(typeof(Tuple{arity}Converter<{generic}>))]\npublic sealed record {tuple}({parameters});\
            \n\npublic sealed class {converter} : JsonConverter<{tuple}>\n{{\n    public override {tuple} Read(ref Utf8JsonReader reader, Type typeToConvert, JsonSerializerOptions options)\
            \n    {{\n{read}\n        reader.Read();\n        return new({items});\n    }}\
            \n\n    public override void Write(Utf8JsonWriter writer, {tuple} value, JsonSerializerOptions options)\
            \n    {{\n        writer.WriteStartArray();\n{write}\n        writer.WriteEndArray();\n    }}\n}}"
    )
}
