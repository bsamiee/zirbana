use core::fmt::Display;

use itertools::Itertools;
use oci_spec::image::Digest;
use serde::Serialize;
use serde_json::{Value, json};
use zirbana_registry::sha256;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Files<'stage> {
    Stage,
    Difference { from: &'stage str, to: &'stage str },
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub(crate) struct Instruction(String);

impl Instruction {
    pub(crate) fn argument(name: &str, default: Option<&str>) -> Self { Self(format!("ARG {name}{}", default.map_or_default(|value| format!("={}", escaped(value))))) }
    pub(crate) fn folder(path: &str) -> Self { Self(format!("WORKDIR {}", escaped(path))) }
    pub(crate) fn search_path(folder: &str) -> Self { Self(format!("ENV PATH={folder}:$PATH")) }

    pub(crate) fn environment<'value>(variables: impl IntoIterator<Item = (&'static str, &'value str)>) -> Self {
        Self(format!("ENV {}", variables.into_iter().map(|(name, value)| format!("{name}={}", escaped(value))).format(" ")))
    }

    pub(crate) fn run(mounts: &str, words: &[String]) -> Self { Self(format!("RUN {mounts}{}", json!(words))) }

    pub(crate) fn archive(name: &str) -> Self { Self(format!("ADD /{name} /")) }
    pub(crate) fn copy(from: Option<&str>, source: &str, to: &str) -> Self { Self(format!("COPY {}{}", origin(from), json!([literal(source), escaped(to)]))) }

    pub(crate) fn copy_parts(from: Option<&str>, root: &str, paths: impl IntoIterator<Item: Display>, to: &str) -> Self {
        let sources = paths.into_iter().map(|path| literal(&format!("{root}/./{path}")));
        let lines = sources.chain([format!("{}/", escaped(to))]).map(Value::from);
        Self(format!("COPY --parents {}[{}]", origin(from), lines.format(", \\\n  ")))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "Definitions, scopes and evaluations hold text, lists and maps of text, flags and platforms alone")]
pub(crate) fn identity(value: &impl Serialize) -> Digest { sha256(&serde_jcs::to_vec(value).expect("canonical JSON of text")) }

pub(crate) fn stage<'stage>(name: &str, base: &str, instructions: impl IntoIterator<Item = &'stage Instruction>) -> String {
    format!("FROM {base} AS {name}\n{}\n\n", instructions.into_iter().format("\n"))
}

fn origin(stage: Option<&str>) -> String { stage.map_or_default(|stage| format!("--from={stage} ")) }

fn escaped(text: &str) -> String { text.chars().format_with("", |character, write| if r#"\$"' "#.contains(character) { write(&format_args!("\\{character}")) } else { write(&character) }).to_string() }

fn literal(path: &str) -> String {
    let pattern = path.chars().format_with("", |character, write| match character {
        '*' | '?' | '\\' | '^' | '[' | '!' => write(&format_args!(r"[\{character}]")),
        plain => write(&plain),
    });
    escaped(&pattern.to_string())
}
