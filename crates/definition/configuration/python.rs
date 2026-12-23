use std::collections::BTreeMap;

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::AsSnakeCase;
use zirbana::app::App;
use zirbana::resource::connection::{Connection, Encoding, Field, Property};

use crate::variables::{RESOURCES_HEADING, SettingBinding, Variables, fixture, form, formatted, malformed, record, records, unread, unset};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn render(app: &App, variables: Variables<'_>) -> String {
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
                    Encoding::Port => quote!($name: int),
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
    };
    let needs = variables.needs.iter().map(|(key, need)| (AsSnakeCase(key.as_ref()).to_string(), record(need), need)).collect::<Vec<_>>();
    let fixtures = needs.iter().filter_map(|(name, class, need)| Some((name, class, need, fixture(app, need)?))).collect::<Vec<_>>();
    let settings = variables.settings.into_iter().map(|SettingBinding { key, variable, hidden }| (AsSnakeCase(key.as_ref()).to_string(), variable, hidden)).collect::<Vec<_>>();
    let reads = variables.readers;
    let typed = needs.iter().map(|(name, class, _)| quote!($name: $class));
    let typed = typed.chain(settings.iter().map(|(name, _, hidden)| text(name, *hidden))).collect::<Vec<_>>();
    let found = needs.iter().map(|(name, class, need)| {
        let values = need.fields.iter().map(|read| (spelled(read.property), reader(read.variable.as_ref(), read.encoding)));
        quote!($name=$class($(for (property, value) in values join (, ) => $property=$value)),)
    });
    let found = found.chain(settings.iter().map(|(name, variable, _)| quote!($name=read.text($(quoted(variable.as_ref()))),)));
    let browser = matches!(app.source, zirbana::app::source::Source::Files(_));
    let supplied = if browser { quote!(values) } else { quote!($(python::import_module("os")).environ if values is None else values) };
    let refused = format!(r#"raise LookupError(f"{}")"#, unread(app.id.name(), "{', '.join(self.refused)}"));
    let formed = |read: Encoding| form(read).map(|form| quote!($(quoted(form))));
    let (port, flag) = (formed(Encoding::Port), formed(Encoding::Flag));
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
                            case value if $(python::import("re", "fullmatch"))("[1-9][0-9]{0,4}", value) and (port := int(value)) <= $(u16::MAX.to_string()):
                                return port
                            case value:
                                self._malformed(name, value, $port)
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
            read = _Reader($supplied)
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
        $(for (class, need) in records(&variables.needs) => $(declared(&class, need))$['\n'])
        $dataclass
        class Resources:
            $(for line in &typed => $line$['\r'])
            $(if typed.is_empty() { pass })
        $['\n']
        def resources($(if reads.is_empty() { _values } else { values }): $mapping[str, str]$(if !browser { $[' ']| None = None }), /) -> Resources:
            $body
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
            $(if fixtures.is_empty() { pass })
        $['\n']
        $(if fixtures.is_empty() {
            fixtures: $fixed = Fixtures()
        } else {
            fixtures: $fixed = Fixtures(
                $(for (name, class, _, request) in &fixtures =>
                    $(name.as_str())=Fixture(request=$(quoted(request.to_string())), record=$(class.as_str()), read=$(format!("_read_{}", AsSnakeCase(class)))),$['\r']
                )
            )
        })
    };
    format!("# {RESOURCES_HEADING}\n\n{}", formatted(&tokens))
}
