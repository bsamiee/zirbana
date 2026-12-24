use std::collections::BTreeMap;

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::AsSnakeCase;
use zirbana::app::App;
use zirbana::names::PYTHON_KEYWORDS;
use zirbana::resource::connection::{Connection, Encoding, Field, Property};

use crate::variables::{RESOURCES_HEADING, SettingBinding, Variables, fixture, form, formatted, malformed, record, records, unread, unset};

#[cfg(feature = "postgres")]
pub(crate) mod queries;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn render(app: &App, variables: Variables<'_>, queries: Option<python::Tokens>) -> String {
    let dataclass = &quote!(@$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True, kw_only=True));
    let field = &python::import("dataclasses", "field");
    let fixed = &python::import("typing", "Final");
    let dumps = &python::import("json", "dumps");
    let mapping = &python::import("collections.abc", "Mapping");
    let class_var = &python::import("typing", "ClassVar");
    let literal_type = &python::import("typing", "Literal");
    let callable = python::import("collections.abc", "Callable");
    let spelled = |property: Property| AsSnakeCase(property.to_string()).to_string();
    let text = |name: &str, hidden: bool| if hidden { quote!($name: str = $field(repr=False)) } else { quote!($name: str) };
    let declared = |class: &str, need: &Connection<'_>| {
        let lines = need
            .fields
            .iter()
            .map(|&Field { property, encoding, confidential, .. }| {
                let name = spelled(property);
                match encoding {
                    Encoding::Text | Encoding::Store => text(&name, confidential),
                    Encoding::Port | Encoding::Integer => quote!($name: int),
                    Encoding::Flag => quote!($name: bool),
                }
            })
            .collect::<Vec<_>>();
        let role = need.request.queue_role().map(|role| {
            let literal: python::Tokens = quote!($(quoted(role.to_string())));
            quote!(role: $class_var[$literal_type[$(&literal)]] = $literal)
        });
        quote! {
            $dataclass
            class $class:
                $(for line in &lines => $line$['\r'])
                $(if lines.is_empty() && role.is_none() { pass })
                $role
        }
    };
    let reader = |variable: &str, read: Encoding| match read {
        Encoding::Text | Encoding::Store => quote!(read.text($(quoted(variable)))),
        Encoding::Port => quote!(read.port($(quoted(variable)))),
        Encoding::Flag => quote!(read.flag($(quoted(variable)))),
        Encoding::Integer => quote!(read.integer($(quoted(variable)))),
    };
    let named = |key: &str| {
        let name = AsSnakeCase(key).to_string();
        if PYTHON_KEYWORDS.binary_search(&name.as_str()).is_ok() { format!("{name}_") } else { name }
    };
    let resources = variables.resources.iter().map(|(key, need)| (named(key.as_ref()), record(need), need)).collect::<Vec<_>>();
    let fixtures = resources.iter().filter_map(|(name, class, need)| Some((name, class, need, fixture(app, need)?))).collect::<Vec<_>>();
    let settings = variables.settings.into_iter().map(|SettingBinding { key, variable, hidden, encoding }| {
        let value = match encoding {
            Encoding::Text | Encoding::Store => "str",
            Encoding::Port | Encoding::Integer => "int",
            Encoding::Flag => "bool",
        };
        (named(key.as_ref()), variable, hidden, encoding, value)
    });
    let settings = settings.collect::<Vec<_>>();
    let reads = variables.readers;
    let typed = resources.iter().map(|(name, class, _)| quote!($name: $class));
    let typed = typed.chain(settings.iter().map(|(name, _, hidden, _, value)| if *hidden { text(name, true) } else { quote!($name: $(*value)) })).collect::<Vec<_>>();
    let resources = resources.iter().map(|(name, class, need)| {
        let values = need.fields.iter().map(|read| (spelled(read.property), reader(read.variable.as_ref(), read.encoding)));
        let value = quote!($class($(for (property, value) in values join (, ) => $property=$value)));
        (name.as_str(), class.as_str(), !need.fields.is_empty(), value)
    });
    let setting_readers = settings.iter().map(|(name, variable, _, encoding, value)| (name.as_str(), *value, true, reader(variable.as_ref(), *encoding)));
    let readers = resources.chain(setting_readers).map(|(name, class, uses_values, value)| (name, class, uses_values, value, format!("_decode_{name}"))).collect::<Vec<_>>();
    let found = readers.iter().map(|(name, _, uses_values, _, decode)| {
        let argument = uses_values.then(|| quote!(read));
        quote!($(*name)=$decode($argument),)
    });
    let browser = matches!(app.source, zirbana::app::source::Source::Files(_));
    let environment = &quote!($(python::import_module("os")).environ);
    let supplied = if browser { quote!(values) } else { quote!($environment if values is None else values) };
    let input = &quote!($mapping[str, str]$(if !browser { $[' ']| None = None }));
    let getters = readers.iter().map(|(name, class, uses_values, _, decode)| {
        let getter = format!("get_{name}");
        let source = if browser { quote!(values) } else { environment.clone() };
        quote! {
            def $getter($(if browser { $(if *uses_values { values } else { _values }): $mapping[str, str], / })) -> $(*class):
                $(if *uses_values {
                    read = _Reader($source)
                    return read.done($decode(read))
                } else {
                    return $decode()
                })
        }
    });
    let refused = format!(r#"raise LookupError(f"{}")"#, unread(app.id.name(), "{', '.join(self.refused)}"));
    let formed = |read: Encoding| form(read).map(|form| quote!($(quoted(form))));
    let [port, flag, integer] = [Encoding::Port, Encoding::Flag, Encoding::Integer].map(formed);
    let parser = (!reads.is_empty()).then(|| {
        quote! {
            class _Reader:
                def __init__(self, values: $mapping[str, str], /) -> None:
                    self.values = values
                    self.refused: list[str] = []
                $['\n']
                def _read(self, name: str, /) -> str | None:
                    if (value := self.values.get(name)) is None:
                        self.refused.append($(format!(r#"f"{}""#, unset("{name}"))))
                    return value
                $(if reads.iter().any(|held| !matches!(held, Encoding::Text)) {
                    $['\n']
                    def _malformed(self, name: str, value: str, form: str, /) -> None:
                        shown = $dumps(value, ensure_ascii=False)
                        self.refused.append($(format!(r#"f"{}""#, malformed("{name}", "{shown}", "{form}"))))
                })
                $(if reads.contains(&Encoding::Text) {
                    $['\n']
                    def text(self, name: str, /) -> str:
                        return self._read(name) or ""
                })
                $(if reads.contains(&Encoding::Port) {
                    $['\n']
                    def port(self, name: str, /) -> int:
                        match self._read(name):
                            case None:
                                return 0
                            case value if 1 <= len(value) <= 5 and value.isascii() and value.isdecimal() and not value.startswith("0") and (port := int(value)) <= $(u16::MAX.to_string()):
                                return port
                            case value:
                                self._malformed(name, value, $port)
                                return 0
                })
                $(if reads.contains(&Encoding::Integer) {
                    $['\n']
                    def integer(self, name: str, /) -> int:
                        match self._read(name):
                            case None:
                                return 0
                            case value if (digits := value.removeprefix("-")).isascii() and digits.isdecimal():
                                return int(value)
                            case value:
                                self._malformed(name, value, $integer)
                                return 0
                })
                $(if reads.contains(&Encoding::Flag) {
                    $['\n']
                    def flag(self, name: str, /) -> bool:
                        match self._read(name):
                            case None | "false":
                                return False
                            case "true":
                                return True
                            case value:
                                self._malformed(name, value, $flag)
                                return False
                })
                $['\n']
                def done[R](self, found: R, /) -> R:
                    if self.refused:
                        $refused
                    return found
        }
    });
    let body = match (typed.is_empty(), reads.is_empty()) {
        (true, _) => quote!(return Resources()),
        (false, true) => quote! {
            return Resources(
                $(for line in found => $line$['\r'])
            )
        },
        (false, false) => quote! {
            read = _Reader($(&supplied))
            return read.done(Resources(
                $(for line in found => $line$['\r'])
            ))
        },
    };
    let fixture_classes = fixtures.iter().map(|(_, class, need, _)| (class.as_str(), *need)).collect::<BTreeMap<_, _>>();
    let fixture_read = fixture_classes.into_iter().map(|(class, need)| {
        let load = format!("_read_{}", AsSnakeCase(class));
        let values = need.fields.iter().map(|read| (spelled(read.property), reader(&read.property.to_string(), read.encoding))).collect::<Vec<_>>();
        let parameter = if values.is_empty() { "_values" } else { "values" };
        quote! {
            def $load($parameter: $mapping[str, str], /) -> $class:
                $(if values.is_empty() {
                    return $class()
                } else {
                    read = _Reader(values)
                    return read.done($class($(for (property, value) in values join (, ) => $property=$value)))
                })
        }
    });
    let tokens: python::Tokens = quote! {
        $(if let Some(parser) = parser => $parser$['\n'])
        $(for (class, need) in records(&variables.resources) => $(declared(&class, need))$['\n'])
        $(for (_, class, uses_values, value, decode) in &readers =>
            def $decode($(if *uses_values { read: _Reader, / })) -> $(*class):
                return $value
            $['\n']
        )
        $(for getter in getters => $getter$['\n'])
        $dataclass
        class Resources:
            $(for line in &typed => $line$['\r'])
            $(if typed.is_empty() { pass })
        $['\n']
        def resources($(if reads.is_empty() { _values } else { values }): $input, /) -> Resources:
            $body
        $(if !fixtures.is_empty() {
            $['\n']
            $dataclass
            class Fixture[R]:
                request: str
                record: type[R]
                read: $callable[[$mapping[str, str]], R] = $field(repr=False)
            $['\n']
            $(for load in fixture_read => $load$['\n'])
            $dataclass
            class Fixtures:
                $(for (name, class, _, _) in &fixtures => $(name.as_str()): Fixture[$(class.as_str())]$['\r'])
            $['\n']
            fixtures: $fixed = Fixtures(
                $(for (name, class, _, request) in &fixtures =>
                    $(name.as_str())=Fixture(request=$(quoted(request.to_string())), record=$(class.as_str()), read=$(format!("_read_{}", AsSnakeCase(class)))),$['\r']
                )
            )
        })
        $(if let Some(statements) = queries => $['\n']$statements)
    };
    format!("# {RESOURCES_HEADING}\n\n{}", formatted(&tokens))
}
