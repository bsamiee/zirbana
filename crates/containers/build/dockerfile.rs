use core::fmt::{self, Display, Formatter};
use std::collections::BTreeSet;

use itertools::Itertools;
use oci_spec::image::Digest;
use serde::Serialize;
use serde_json::Value;
use zirbana_registry::sha256;

use crate::variables::VariableName;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Files<'stage> {
    Stage,
    Difference { from: &'stage str, to: &'stage str },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stage {
    pub(crate) name: &'static str,
    pub(crate) base: String,
    pub(crate) native: bool = false,
    pub(crate) instructions: Vec<Instruction>,
}

impl Display for Stage {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        let Self { name, base, native, instructions } = self;
        let platform = if *native { "--platform=$BUILDPLATFORM " } else { "" };
        writeln!(out, "FROM {platform}{base} AS {name}")?;
        instructions.iter().try_for_each(|instruction| writeln!(out, "{instruction}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Instruction {
    Archive(&'static str),
    Argument { name: String, default: Option<String> },
    Copy(FileCopy),
    Environment(Vec<(&'static str, String)>),
    Folder(String),
    Run { command: Command, mounts: Vec<Mount> },
    SearchPath(&'static str),
}

impl Instruction {
    pub(crate) fn environment<V: Into<String>>(variables: impl IntoIterator<Item = (&'static str, V)>) -> Self {
        Self::Environment(variables.into_iter().map(|(name, value)| (name, value.into())).collect())
    }
}

impl Display for Instruction {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Archive(archive) => write!(out, "ADD /{archive} /"),
            Self::Argument { name, default: None } => write!(out, "ARG {name}"),
            Self::Argument { name, default: Some(value) } => write!(out, "ARG {name}={}", Escaped(value)),
            Self::Copy(copy) => copy.fmt(out),
            Self::Environment(variables) => write!(out, "ENV {}", variables.iter().format_with(" ", |(name, value), write| write(&format_args!("{name}={}", Escaped(value))))),
            Self::Folder(path) => write!(out, "WORKDIR {}", Escaped(path)),
            Self::Run { command, mounts } => write!(out, "RUN {}{command}", mounts.iter().format_with("", |mount, write| write(&format_args!("{mount} ")))),
            Self::SearchPath(folder) => write!(out, "ENV PATH={folder}:$PATH"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileCopy {
    pub(crate) from: Option<String> = None,
    pub(crate) files: Selection,
    pub(crate) to: String,
}

impl Display for FileCopy {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        let Self { from, files, to } = self;
        let from = from.iter().format_with("", |stage, write| write(&format_args!("--from={stage} ")));
        match files {
            Selection::Whole(path) => write!(out, "COPY {from}{}", words([Pattern(path).to_string(), Escaped(to).to_string()])),
            Selection::Parts { root, paths } => {
                let sources = paths.iter().map(|path| Pattern(&format!("{root}/./{path}")).to_string());
                let lines = sources.chain([format!("{}/", Escaped(to))]).map(Value::from);
                write!(out, "COPY --parents {from}[{}]", lines.format(", \\\n  "))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Selection {
    Whole(String),
    Parts { root: String, paths: BTreeSet<String> },
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub(crate) enum Command {
    Shell(String),
    #[display("{}", words(_0.iter().cloned()))]
    Words(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub(crate) enum Mount {
    #[display("--mount=type=cache,target={target},id={}-$TARGETPLATFORM,sharing={sharing}{}", scope.digest(), origin.iter().format(""))]
    Cache { target: String, scope: Digest, sharing: Sharing, origin: Option<Origin> },
    #[display("--mount=type=secret,id={_0},env={_0},required=true")]
    Secret(VariableName),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub(crate) enum Sharing {
    Shared,
    Locked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(",from={stage},source={folder}")]
pub(crate) struct Origin {
    pub(crate) stage: &'static str,
    pub(crate) folder: &'static str,
}

struct Escaped<'text>(&'text str);

impl Display for Escaped<'_> {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        self.0.chars().format_with("", |character, write| if r#"\$"' "#.contains(character) { write(&format_args!("\\{character}")) } else { write(&character) }).fmt(out)
    }
}

struct Pattern<'text>(&'text str);

impl Display for Pattern<'_> {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        let literal = self.0.chars().format_with("", |character, write| match character {
            '*' | '?' | '\\' | '^' | '[' | '!' => write(&format_args!(r"[\{character}]")),
            plain => write(&plain),
        });
        Escaped(&literal.to_string()).fmt(out)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "Definitions, scopes and evaluations hold text, lists and maps of text, flags and platforms alone")]
pub(crate) fn identity(value: &impl Serialize) -> Digest { sha256(&serde_jcs::to_vec(value).expect("canonical JSON of text")) }

fn words(words: impl IntoIterator<Item = String>) -> Value { words.into_iter().collect() }
