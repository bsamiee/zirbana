use core::fmt;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::AsSnakeCase;
use serde::Deserialize;
use zirbana_document::{App, Need, Property, VariableName, given};

use crate::CodegenError;
use crate::property::{PropertyBinding, PropertyType, SettingBinding, form, header, malformed, reads, record, records, request, settings, unread, unset, valued};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const CONFIG: &str = "pyproject.toml";
const MARKER: &str = "__init__.py";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub struct Packages {
    tried: Vec<PathBuf>,
    otherwise: PathBuf,
}

impl Packages {
    pub fn markers(&self) -> impl Iterator<Item = PathBuf> { self.tried.iter().map(|package| package.join(MARKER)) }

    #[must_use]
    pub fn path(self, held: &BTreeSet<PathBuf>) -> PathBuf {
        let Self { tried, otherwise } = self;
        let package = tried.into_iter().find(|package| held.contains(&package.join(MARKER))).unwrap_or(otherwise);
        package.join("zirbana").join(MARKER)
    }
}

#[derive(Deserialize)]
struct Pyproject {
    project: Project,
    #[serde(rename = "build-system", default)]
    system: System,
    #[serde(default)]
    tool: Tool,
}

#[derive(Deserialize)]
struct Project {
    name: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct System {
    #[serde(rename = "build-backend")]
    backend: Backend,
}

#[derive(Default, Deserialize)]
enum Backend {
    #[serde(rename = "hatchling.build")]
    Hatchling,
    #[serde(rename = "maturin")]
    Maturin,
    #[default]
    #[serde(other)]
    Uv,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Tool {
    uv: Uv,
    hatch: Hatch,
    maturin: Maturin,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Uv {
    #[serde(rename = "build-backend")]
    backend: Modules,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Modules {
    #[serde(rename = "module-name")]
    name: Option<String>,
    #[serde(rename = "module-root")]
    root: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
struct Maturin {
    module_name: Option<String>,
    python_source: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Hatch {
    build: HatchBuild,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct HatchBuild {
    packages: Vec<String>,
    targets: Targets,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Targets {
    wheel: Wheel,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Wheel {
    packages: Option<Vec<String>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::literal_string_with_formatting_args, reason = "Each such literal is a hole of an f-string of the module this writes")]
pub fn written(app: &App) -> Result<String, fmt::Error> {
    let dataclass = &quote!(@$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True, kw_only=True));
    let field = &python::import("dataclasses", "field");
    let fixed = &python::import("typing", "Final").qualified();
    let dumps = &python::import("json", "dumps");
    let spelled = |property: Property| AsSnakeCase(property.to_string()).to_string();
    let text = |name: &str, hidden: bool| if hidden { quote!($name: str = $field(repr=False)) } else { quote!($name: str) };
    let declared = |class: &str, need: &Need<'_>| {
        let lines = valued(need).map(|PropertyBinding { property, variable: _, read, hidden }| {
            let name = spelled(property);
            match read {
                PropertyType::Text => text(&name, hidden),
                PropertyType::Port => quote!($name: int),
                PropertyType::Word => quote!($name: $(python::import("typing", "Literal").qualified())[$(quoted(need.member.to_string()))]),
                PropertyType::Flag => quote!($name: bool),
            }
        });
        quote! {
            $dataclass
            class $class:
                $(for line in lines => $line$['\r'])
        }
    };
    let reader = |need: &Need<'_>, variable: &VariableName, read: PropertyType| match read {
        PropertyType::Text => quote!(text($(quoted(variable.to_string())))),
        PropertyType::Port => quote!(port($(quoted(variable.to_string())))),
        PropertyType::Word => quote!(word($(quoted(variable.to_string())), $(quoted(need.member.to_string())))),
        PropertyType::Flag => quote!(flag($(quoted(variable.to_string())))),
    };
    let given = given(app).collect::<Vec<_>>();
    let needs = given.iter().map(|(key, need)| (AsSnakeCase(key.as_ref()).to_string(), record(need.category, need.client_type), need)).collect::<Vec<_>>();
    let settings = settings(app).map(|SettingBinding { key, variable, hidden }| (AsSnakeCase(key.as_ref()).to_string(), variable, hidden)).collect::<Vec<_>>();
    let reads = reads(app, &given);
    let typed = needs.iter().map(|(name, class, _)| quote!($name: $class));
    let typed = typed.chain(settings.iter().map(|(name, _, hidden)| text(name, *hidden))).collect::<Vec<_>>();
    let found = needs.iter().map(|(name, class, need)| {
        let values = valued(need).map(|PropertyBinding { property, variable, read, hidden: _ }| (spelled(property), reader(need, variable, read)));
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
            refused: list[str] = []
            $['\n']
            def read(name: str, /) -> str | None:
                if (value := $(python::import("os", "environ")).get(name)) is None:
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
                        case value if $(python::import("re", "fullmatch"))("[1-9][0-9]{0,4}", value) and int(value) <= 65535:
                            return int(value)
                        case value:
                            malformed(name, value, $port)
                            return 0
            })
            $(if reads.contains(&PropertyType::Word) {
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
        $(for (class, need) in records(&given) => $(declared(&class, need))$['\n'])
        $dataclass
        class Resources:
            $(for line in &typed => $line$['\r'])
            $(if typed.is_empty() { pass })
        $['\n']
        def resources() -> Resources:
            $body
        $['\n']
        $dataclass
        class Fixture[R]:
            request: str
            record: type[R]
        $['\n']
        $dataclass
        class Fixtures:
            $(for (name, class, _) in &needs => $(name.as_str()): Fixture[$(class.as_str())]$['\r'])
            $(if needs.is_empty() { pass })
        $['\n']
        $(if needs.is_empty() {
            fixtures: $fixed = Fixtures()
        } else {
            fixtures: $fixed = Fixtures(
                $(for (name, class, need) in &needs => $(name.as_str())=Fixture(request=$(quoted(request(need))), record=$(class.as_str())),$['\r'])
            )
        })
    };
    tokens.to_file_string().map(|source| format!("# {}\n\n{source}", header(app)))
}

pub fn packages(folder: &Path, config: &str) -> Result<Packages, CodegenError> {
    let refused = |source: toml::de::Error| CodegenError::Pyproject { config: folder.join(CONFIG), source: Box::new(source) };
    let Pyproject { project: Project { name }, system: System { backend }, tool } = toml::from_str(config).map_err(refused)?;
    let Tool { uv: Uv { backend: Modules { name: stated, root } }, hatch: Hatch { build }, maturin } = tool;
    let listed = build.targets.wheel.packages.unwrap_or(build.packages).into_iter().next();
    let joined = |words: &str, split: fn(char) -> bool| words.split(split).filter(|part| !part.is_empty()).collect::<Vec<_>>().join("_");
    let lowered = joined(&name.to_lowercase(), |character| matches!(character, '-' | '_' | '.'));
    let spelled = |words: &str| joined(words, |character| !(character.is_alphanumeric() || matches!(character, '_' | '.')));
    let (raw, normal, source) = (spelled(&name), spelled(&lowered), folder.join("src"));
    let (tried, otherwise) = match (backend, listed, stated, root) {
        (Backend::Hatchling, Some(package), _, _) => (Vec::new(), folder.join(package)),
        (Backend::Hatchling, None, _, _) => (vec![folder.join(&raw), source.join(raw), folder.join(&normal)], source.join(normal)),
        (Backend::Maturin, _, _, _) => {
            let module = maturin.module_name.map_or_else(|| name.replace('-', "_"), |module| module.split('.').take(1).collect());
            (Vec::new(), maturin.python_source.map_or_else(|| folder.to_path_buf(), |python| folder.join(python)).join(module))
        }
        (Backend::Uv, _, None, None) => (vec![source.join(&lowered)], folder.join(lowered)),
        (Backend::Uv, _, stated, root) => {
            let module = stated.map_or_else(|| PathBuf::from(lowered), |module| module.split('.').collect());
            (Vec::new(), folder.join(root.as_deref().unwrap_or("src")).join(module))
        }
    };
    Ok(Packages { tried, otherwise })
}
