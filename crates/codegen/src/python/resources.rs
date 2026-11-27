use core::fmt;
use std::io;
use std::path::{Path, PathBuf};

use genco::lang::python;
use genco::quote;
use genco::tokens::quoted;
use heck::{AsSnakeCase, AsUpperCamelCase};
use serde::Deserialize;

use crate::{App, CodegenError, Need, Read, Valued, header, records, valued};

pub fn written(app: &App) -> Result<String, fmt::Error> {
    const NOT_SET: &str = r#"f"{name} is not set""#;
    const NOT_PORT: &str = r#"f"{name} holds {value!r}, not a port from 1 to 65535""#;
    const NOT_WORD: &str = r#"f"{name} holds {value!r}, not {member!r}""#;
    const NOT_FLAG: &str = r#"f"{name} holds {value!r}, not true or false""#;
    let dataclass = &quote!(@$(python::import("dataclasses", "dataclass"))(frozen=True, slots=True, kw_only=True));
    let field = &python::import("dataclasses", "field");
    let literal = &python::import("typing", "Literal").qualified();
    let fixed = &python::import("typing", "Final").qualified();
    let text = |name: &str, hidden: bool| if hidden { quote!($name: str = $field(repr=False)) } else { quote!($name: str) };
    let declared = |class: &str, need: &Need| {
        let lines = valued(need).map(|Valued { property, variable: _, read, hidden }| {
            let name = AsSnakeCase(property.to_string()).to_string();
            match read {
                Read::Text => text(&name, hidden),
                Read::Port => quote!($name: int),
                Read::Word(member) => quote!($name: $literal[$(quoted(member.to_string()))]),
                Read::Flag => quote!($name: bool),
            }
        });
        quote! {
            $dataclass
            class $class:
                $(for line in lines => $line$['\r'])
        }
    };
    let read = |variable: &str, read: Read| match read {
        Read::Text => quote!(text($(quoted(variable)))),
        Read::Port => quote!(port($(quoted(variable)))),
        Read::Word(member) => quote!(word($(quoted(variable)), $(quoted(member.to_string())))),
        Read::Flag => quote!(flag($(quoted(variable)))),
    };
    let needs = app.needs.iter().map(|(key, need)| (AsSnakeCase(key.as_ref()).to_string(), AsUpperCamelCase(need.category.to_string()).to_string(), need)).collect::<Vec<_>>();
    let settings = app.settings.iter().map(|(key, setting)| (AsSnakeCase(key.as_ref()).to_string(), setting)).collect::<Vec<_>>();
    let reads = needs.iter().flat_map(|(_, _, need)| valued(need)).map(|valued| valued.read).chain(settings.first().map(|_| Read::Text)).collect::<Vec<_>>();
    let reading = |form: fn(&Read) -> bool| reads.iter().any(form);
    let typed = needs.iter().map(|(name, class, _)| quote!($name: $class)).chain(settings.iter().map(|(name, setting)| text(name, setting.secret))).collect::<Vec<_>>();
    let found = needs.iter().map(|(name, class, need)| {
        let values = valued(need).map(|valued| (AsSnakeCase(valued.property.to_string()).to_string(), read(valued.variable, valued.read))).collect::<Vec<_>>();
        quote!($name=$class($(for (property, value) in values join (, ) => $property=$value)),)
    });
    let found = found.chain(settings.iter().map(|(name, setting)| quote!($name=$(read(&setting.variable, Read::Text)),)));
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
                    refused.append($NOT_SET)
                return value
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
                            refused.append($NOT_PORT)
                            return 0
            })
            $(if reading(|held| matches!(held, Read::Word(_))) {
                $['\n']
                def word[Word: str](name: str, member: Word, /) -> Word:
                    if (value := read(name)) is not None and value != member:
                        refused.append($NOT_WORD)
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
                            refused.append($NOT_FLAG)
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
    let shared = needs.iter().map(|(name, class, need)| (name, class, need.request.to_string())).collect::<Vec<_>>();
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
            $(for (name, class, _) in &shared => $(*name): Fixture[$(*class)]$['\r'])
            $(if shared.is_empty() { pass })
        $['\n']
        $(if shared.is_empty() {
            fixtures: $fixed = Fixtures()
        } else {
            fixtures: $fixed = Fixtures(
                $(for (name, class, request) in &shared => $(*name)=Fixture(request=$(quoted(request)), record=$(*class)),$['\r'])
            )
        })
    };
    tokens.to_file_string().map(|source| format!("# {}\n\n{source}", header(app)))
}

#[derive(Deserialize)]
struct Pyproject {
    project: Project,
    #[serde(rename = "build-system")]
    system: Option<System>,
    #[serde(default)]
    tool: Tool,
}

#[derive(Deserialize)]
struct Project {
    name: String,
}

#[derive(Deserialize)]
struct System {
    #[serde(rename = "build-backend")]
    backend: Option<String>,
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

pub fn path(folder: &Path, read: impl FnOnce(&Path) -> io::Result<String>, mut held: impl FnMut(&Path) -> io::Result<bool>) -> Result<PathBuf, CodegenError> {
    let config = folder.join("pyproject.toml");
    let text = read(&config).map_err(|source| CodegenError::Unread { config: config.clone(), source })?;
    let Pyproject { project: Project { name }, system, tool } = toml::from_str(&text).map_err(|source| CodegenError::Project { config: config.clone(), source: Box::new(source) })?;
    let joined = |words: &str, split: fn(char) -> bool| words.split(split).filter(|part| !part.is_empty()).collect::<Vec<_>>().join("_");
    let (tried, otherwise) = match system.and_then(|system| system.backend) {
        Some("hatchling.build") => {
            let listed = tool.hatch.build.targets.wheel.packages.unwrap_or(tool.hatch.build.packages).into_iter().next();
            let found = || {
                let spelled = |words: &str| joined(words, |character| !(character.is_alphanumeric() || matches!(character, '_' | '.')));
                let stems = [spelled(&name), spelled(&joined(&name.to_lowercase(), |character| matches!(character, '-' | '_' | '.')))];
                (stems.iter().flat_map(|stem| [folder.join(stem), folder.join("src").join(stem)]).collect(), folder.join(&stems[0]))
            };
            listed.map_or_else(found, |package| (Vec::new(), folder.join(package)))
        }
        Some("maturin") => {
            let module = tool.maturin.module_name.and_then(|module| module.split('.').next().map(str::to_owned)).unwrap_or_else(|| name.replace('-', "_"));
            (Vec::new(), tool.maturin.python_source.map_or_else(|| folder.to_owned(), |source| folder.join(source)).join(module))
        }
        Some(_) | None => {
            let Modules { name: stated, root } = tool.uv.backend;
            let module = stated.map_or_else(|| PathBuf::from(joined(&name.to_ascii_lowercase(), |character| matches!(character, '-' | '_' | '.'))), |module| module.split('.').collect());
            (vec![folder.join(root.as_deref().unwrap_or("src")).join(&module)], folder.join(module))
        }
    };
    let mut marked = tried.into_iter().map(|package| {
        let marker = package.join("__init__.py");
        held(&marker).map(|held| held.then_some(package)).map_err(|source| CodegenError::Unread { config: marker, source })
    });
    let package = marked.find_map(Result::transpose).transpose()?.unwrap_or(otherwise);
    Ok(package.join("zirbana/__init__.py"))
}
