#![feature(error_reporter)]

use core::error::Error;
use core::fmt;
use std::collections::BTreeMap;
use std::error::Report;
use std::io;
use std::path::{Path, PathBuf};

use clap::Parser;
use ignore::WalkBuilder;
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana_codegen::{CodegenError, Description, python, typescript};
use zirbana_document::Document;

use crate::bump::Unbumped;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Parser)]
enum Command {
    #[command(about = "Generate the document schema and declaration packages")]
    Write,
    #[command(about = "Resolve the catalog's image tags to multi-platform digests")]
    Bump,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum XtaskError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Walk(#[from] ignore::Error),
    #[error(transparent)]
    Description(#[from] serde_json::Error),
    #[error(fmt = listed)]
    Unwritten(NEVec<CodegenError>),
    #[error(fmt = listed)]
    Unbumped(NEVec<Unbumped>),
}

fn listed<E: Error>(errors: &NEVec<E>, out: &mut fmt::Formatter<'_>) -> fmt::Result {
    let (first, rest) = errors.split_first();
    write!(out, "{}", Report::new(first))?;
    rest.iter().try_for_each(|error| write!(out, "\n{}", Report::new(error)))
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn write(root: &Path) -> Result<(), XtaskError> {
    let javascript = root.join("packages/javascript/zirbana");
    let python = root.join("packages/python/zirbana");
    let schema = schemars::schema_for!(Document);
    let description = Description::read(schema.as_value()).map_err(XtaskError::Unwritten)?;
    let modules = [(&javascript, typescript::modules(&description)), (&python, python::modules(&description))]
        .into_iter()
        .map(|(package, result)| result.map_or_else(Validated::Fail, |files| Validated::Good(files.into_iter().map(move |(path, body)| (package.join(path), body)).collect::<Vec<_>>())))
        .collect::<Validated<Vec<_>, _>>()
        .ok()
        .map_err(XtaskError::Unwritten)?;
    let version = format!("__all__ = [\"version\"]\n\nversion = \"{}\"\n", env!("CARGO_PKG_VERSION"));
    let files = modules
        .into_iter()
        .flatten()
        .chain([(python.join("python/zirbana/_generated/_version.py"), version), (root.join("zirbana.schema.json"), format!("{}\n", serde_json::to_string_pretty(&schema)?))])
        .collect::<BTreeMap<PathBuf, _>>();

    files.iter().try_for_each(|(path, text)| match fs_err::read(path) {
        Ok(bytes) if bytes == text.as_bytes() => Ok(()),
        Ok(_) => fs_err::write(path, text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs_err::create_dir_all(path.with_file_name("")).and_then(|()| fs_err::write(path, text)),
        Err(error) => Err(error),
    })?;

    [(javascript.join("generated"), "ts"), (python.join("python/zirbana/_generated"), "py")].into_iter().try_for_each(|(folder, extension)| {
        WalkBuilder::new(folder).build().try_for_each(|entry| {
            let entry = entry?;
            let path = entry.path();
            match entry.file_type() {
                Some(kind) if kind.is_file() && path.extension().is_some_and(|suffix| suffix == extension) && !files.contains_key(path) => fs_err::remove_file(path).map_err(XtaskError::from),
                _ => Ok(()),
            }
        })
    })
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod bump;

fn main() -> Result<(), Report<XtaskError>> {
    let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.."));
    match Command::parse() {
        Command::Write => write(root),
        Command::Bump => bump::bumped(root),
    }
    .map_err(Report::new)
}
