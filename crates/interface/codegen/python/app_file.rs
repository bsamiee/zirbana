use core::fmt;

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::AsSnakeCase;
use zirbana_document::application::{App, Need};
use zirbana_document::catalog::{Member, Property};
use zirbana_document::names::VariableName;

use crate::property::{Access, PropertyBinding, PropertyType, RESOURCES_HEADING, SettingBinding, fixture, form, malformed, record, records, unread, unset, valued};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::literal_string_with_formatting_args, reason = "Each such literal is a hole of an f-string of the module this writes")]
pub(crate) fn written(app: &App, access: Access<'_>) -> Result<String, fmt::Error> {
    let dataclass = &quote!(@$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True, kw_only=True));
    let field = &python::import("dataclasses", "field");
    let fixed = &python::import("typing", "Final").qualified();
    let dumps = &python::import("json", "dumps");
    let mapping = python::import("collections.abc", "Mapping");
    let spelled = |property: Property| AsSnakeCase(property.to_string()).to_string();
    let text = |name: &str, hidden: bool| if hidden { quote!($name: str = $field(repr=False)) } else { quote!($name: str) };
    let declared = |class: &str, need: &Need<'_>| {
        let lines = valued(need).map(|PropertyBinding { property, variable: _, read, hidden }| {
            let name = spelled(property);
            match read {
                PropertyType::Text => text(&name, hidden),
                PropertyType::Port => quote!($name: int),
                PropertyType::Word(member) => quote!($name: $(python::import("typing", "Literal").qualified())[$(quoted(member.to_string()))]),
                PropertyType::Flag => quote!($name: bool),
            }
        });
        let role = need.request.queue_role().map(|role| {
            let literal: python::Tokens = quote!($(quoted(role.to_string())));
            let class_var = python::import("typing", "ClassVar");
            let literal_type = python::import("typing", "Literal");
            quote!(role: $class_var[$literal_type[$(&literal)]] = $literal)
        });
        quote! {
            $dataclass
            class $class:
                $(for line in lines => $line$['\r'])
                $role
        }
    };
    let reader = |variable: &VariableName, read: PropertyType<Member>| match read {
        PropertyType::Text => quote!(text($(quoted(variable.to_string())))),
        PropertyType::Port => quote!(port($(quoted(variable.to_string())))),
        PropertyType::Word(member) => quote!(word($(quoted(variable.to_string())), $(quoted(member.to_string())))),
        PropertyType::Flag => quote!(flag($(quoted(variable.to_string())))),
    };
    let needs = access.needs.iter().map(|(key, need)| (AsSnakeCase(key.as_ref()).to_string(), record(need), need)).collect::<Vec<_>>();
    let fixtures = needs.iter().filter_map(|(name, class, need)| Some((name, class, fixture(need)?))).collect::<Vec<_>>();
    let settings = access.settings.into_iter().map(|SettingBinding { key, variable, hidden }| (AsSnakeCase(key.as_ref()).to_string(), variable, hidden)).collect::<Vec<_>>();
    let reads = access.readers;
    let typed = needs.iter().map(|(name, class, _)| quote!($name: $class));
    let typed = typed.chain(settings.iter().map(|(name, _, hidden)| text(name, *hidden))).collect::<Vec<_>>();
    let found = needs.iter().map(|(name, class, need)| {
        let values = valued(need).map(|PropertyBinding { property, variable, read, hidden: _ }| (spelled(property), reader(variable, read)));
        quote!($name=$class($(for (property, value) in values join (, ) => $property=$value)),)
    });
    let found = found.chain(settings.iter().map(|(name, variable, _)| quote!($name=text($(quoted(variable.to_string()))),)));
    let refused = format!(r#"raise LookupError(f"{}")"#, unread(app.id.name(), "{', '.join(refused)}"));
    let formed = |read: PropertyType| form(read).map(|form| quote!($(quoted(form))));
    let (port, flag) = (formed(PropertyType::Port), formed(PropertyType::Flag));
    let body = if reads.is_empty() {
        quote!(return Resources())
    } else {
        quote! {
            values = $(python::import("os", "environ")) if values is None else values
            refused: list[str] = []
            $['\n']
            def read(name: str, /) -> str | None:
                if (value := values.get(name)) is None:
                    refused.append($(format!(r#"f"{}""#, unset("{name}"))))
                return value
            $(if reads.iter().any(|held| !matches!(held, PropertyType::Text)) {
                $['\n']
                def malformed(name: str, value: str, form: str, /) -> None:
                    shown = $dumps(value, ensure_ascii=False)
                    refused.append($(format!(r#"f"{}""#, malformed("{name}", "{shown}", "{form}"))))
            })
            $(if reads.contains(&PropertyType::Text) {
                $['\n']
                def text(name: str, /) -> str:
                    return read(name) or ""
            })
            $(if reads.contains(&PropertyType::Port) {
                $['\n']
                def port(name: str, /) -> int:
                    match read(name):
                        case None:
                            return 0
                        case value if $(python::import("re", "fullmatch"))("[1-9][0-9]{0,4}", value) and (port := int(value)) <= $(u16::MAX.to_string()):
                            return port
                        case value:
                            malformed(name, value, $port)
                            return 0
            })
            $(if reads.contains(&PropertyType::Word(())) {
                $['\n']
                def word[Word: str](name: str, member: Word, /) -> Word:
                    if (value := read(name)) is not None and value != member:
                        malformed(name, value, $dumps(member))
                    return member
            })
            $(if reads.contains(&PropertyType::Flag) {
                $['\n']
                def flag(name: str, /) -> bool:
                    match read(name):
                        case None | "false":
                            return False
                        case "true":
                            return True
                        case value:
                            malformed(name, value, $flag)
                            return False
            })
            $['\n']
            found = Resources(
                $(for line in found => $line$['\r'])
            )
            if refused:
                $refused
            return found
        }
    };
    let tokens: python::Tokens = quote! {
        $(for (class, need) in records(&access.needs) => $(declared(&class, need))$['\n'])
        $dataclass
        class Resources:
            $(for line in &typed => $line$['\r'])
            $(if typed.is_empty() { pass })
        $['\n']
        def resources(values: $mapping[str, str] | None = None, /) -> Resources:
            $body
        $['\n']
        $dataclass
        class Fixture[R]:
            request: str
            record: type[R]
        $['\n']
        $dataclass
        class Fixtures:
            $(for (name, class, _) in &fixtures => $(name.as_str()): Fixture[$(class.as_str())]$['\r'])
            $(if fixtures.is_empty() { pass })
        $['\n']
        $(if fixtures.is_empty() {
            fixtures: $fixed = Fixtures()
        } else {
            fixtures: $fixed = Fixtures(
                $(for (name, class, request) in &fixtures => $(name.as_str())=Fixture(request=$(quoted(request)), record=$(class.as_str())),$['\r'])
            )
        })
    };
    tokens.to_file_string().map(|source| format!("# {RESOURCES_HEADING}\n\n{source}"))
}
