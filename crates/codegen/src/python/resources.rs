use core::fmt;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::AsSnakeCase;
use serde::Deserialize;
use zirbana_catalog::Property;

use crate::{App, ConfigError, Need, Read, Valued, header, record, records, valued};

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

pub fn written(app: &App) -> Result<String, fmt::Error> {
    let dataclass = &quote!(@$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True, kw_only=True));
    let field = &python::import("dataclasses", "field");
    let fixed = &python::import("typing", "Final").qualified();
    let dumps = &python::import("json", "dumps");
    let spelled = |property: Property| AsSnakeCase(property.to_string()).to_string();
    let text = |name: &str, hidden: bool| if hidden { quote!($name: str = $field(repr=False)) } else { quote!($name: str) };
    let declared = |class: &str, need: &Need| {
        let lines = valued(need).map(|Valued { property, variable: _, read, hidden }| {
            let name = spelled(property);
            match read {
                Read::Text => text(&name, hidden),
                Read::Port => quote!($name: int),
                Read::Word(member) => quote!($name: $(python::import("typing", "Literal").qualified())[$(quoted(member.to_string()))]),
                Read::Flag => quote!($name: bool),
            }
        });
        quote! {
            $dataclass
            class $class:
                $(for line in lines => $line$['\r'])
        }
    };
    let reader = |variable: &str, read: Read| match read {
        Read::Text => quote!(text($(quoted(variable)))),
        Read::Port => quote!(port($(quoted(variable)))),
        Read::Word(member) => quote!(word($(quoted(variable)), $(quoted(member.to_string())))),
        Read::Flag => quote!(flag($(quoted(variable)))),
    };
    let needs = app.needs.iter().map(|(key, need)| (AsSnakeCase(key.as_ref()).to_string(), record(need), need)).collect::<Vec<_>>();
    let settings = app.settings.iter().map(|(key, setting)| (AsSnakeCase(key.as_ref()).to_string(), setting)).collect::<Vec<_>>();
    let reads = needs.iter().flat_map(|(_, _, need)| valued(need)).map(|valued| valued.read);
    let reads = reads.chain(settings.first().map(|_| Read::Text)).collect::<Vec<_>>();
    let reading = |form: fn(&Read) -> bool| reads.iter().any(form);
    let typed = needs.iter().map(|(name, class, _)| quote!($name: $class));
    let typed = typed.chain(settings.iter().map(|(name, setting)| text(name, setting.secret))).collect::<Vec<_>>();
    let found = needs.iter().map(|(name, class, need)| {
        let values = valued(need).map(|Valued { property, variable, read, hidden: _ }| (spelled(property), reader(variable, read)));
        quote!($name=$class($(for (property, value) in values join (, ) => $property=$value)),)
    });
    let found = found.chain(settings.iter().map(|(name, setting)| quote!($name=$(reader(&setting.variable, Read::Text)),)));
    let called = &app.name;
    let refused = format!(r#"raise LookupError(f"app {called} cannot read its resources: {{', '.join(refused)}}: start it with `zirbana exec {called} -- <command>`")"#);
    let body = if reads.is_empty() {
        quote!(return Resources())
    } else {
        quote! {
            refused: list[str] = []
            $['\n']
            def read(name: str, /) -> str | None:
                if (value := $(python::import("os", "environ")).get(name)) is None:
                    refused.append($(r#"f"{name} is not set""#))
                return value
            $(if reading(|held| !matches!(held, Read::Text)) {
                $['\n']
                def malformed(name: str, value: str, form: str, /) -> None:
                    refused.append($(r#"f"{name} holds {"#)$dumps$(r#"(value, ensure_ascii=False)}, not {form}""#))
            })
            $(if reading(|held| matches!(held, Read::Text)) {
                $['\n']
                def text(name: str, /) -> str:
                    return read(name) or ""
            })
            $(if reading(|held| matches!(held, Read::Port)) {
                $['\n']
                def port(name: str, /) -> int:
                    match read(name):
                        case None:
                            return 0
                        case value if $(python::import("re", "fullmatch"))("[1-9][0-9]{0,4}", value) and int(value) <= 65535:
                            return int(value)
                        case value:
                            malformed(name, value, "a port from 1 to 65535")
                            return 0
            })
            $(if reading(|held| matches!(held, Read::Word(_))) {
                $['\n']
                def word[Word: str](name: str, member: Word, /) -> Word:
                    if (value := read(name)) is not None and value != member:
                        malformed(name, value, $dumps(member))
                    return member
            })
            $(if reading(|held| matches!(held, Read::Flag)) {
                $['\n']
                def flag(name: str, /) -> bool:
                    match read(name):
                        case None | "false":
                            return False
                        case "true":
                            return True
                        case value:
                            malformed(name, value, "true or false")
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
        $(for (class, need) in records(app) => $(declared(&class, need))$['\n'])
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
                $(for (name, class, need) in &needs => $(name.as_str())=Fixture(request=$(quoted(need.request.to_string())), record=$(class.as_str())),$['\r'])
            )
        })
    };
    tokens.to_file_string().map(|source| format!("# {}\n\n{source}", header(app)))
}

pub fn packages(folder: &Path, config: &str) -> Result<Packages, ConfigError> {
    let refused = |source: toml::de::Error| ConfigError::Pyproject { config: folder.join(CONFIG), source: Box::new(source) };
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
