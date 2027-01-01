use core::error::Error;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use cargo_metadata::MetadataCommand;
use itertools::Itertools;
use zirbana::project::{Document, Version};
use zirbana_bindings::operations::{Operations, Protocol, ResultParameter, Sources};
use zirbana_bindings::{Builders, Language};
use zirbana_deployment::Failure;
use zirbana_deployment::host::progress::Progress;
use zirbana_deployment::requests::databases::{DatabaseReport, QueueReport};
use zirbana_deployment::requests::{Operation, OperationResult, PROGRESS_PREFIX, Visitor, each};
use zirbana_jobs::bindings;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Changes {
    pub written: BTreeMap<PathBuf, String>,
    pub removed: Vec<PathBuf>,
}

impl Changes {
    pub fn new() -> Result<Self, Box<dyn Error>> {
        let root = MetadataCommand::new().no_deps().exec()?.workspace_root.into_std_path_buf();
        let sources = sources()?.into_iter().map(|(path, source)| (root.join(path), source)).collect::<BTreeMap<_, _>>();
        let entries = sources.keys().filter_map(|path| path.parent()).unique().map(fs_err::read_dir).flatten_ok().map(Result::flatten);
        let is_generated = |text: &String| text.lines().take(2).any(|line| line.contains("`cargo xtask generate`"));
        let present = entries.map_ok(|entry| entry.path()).filter_map_ok(|path| fs_err::read_to_string(&path).ok().filter(is_generated).map(|text| (path, text)));
        let present = present.collect::<io::Result<BTreeMap<_, _>>>()?;
        let removed = present.keys().filter(|path| !sources.contains_key(*path)).cloned().collect();
        Ok(Self { written: sources.into_iter().filter(|(path, source)| present.get(path) != Some(source)).collect(), removed })
    }

    pub fn apply(&self) -> io::Result<()> {
        self.written.iter().try_for_each(|(path, source)| fs_err::write(path, source))?;
        self.removed.iter().try_for_each(fs_err::remove_file)
    }
}

struct Contracts(Operations<'static>);

impl Visitor for Contracts {
    fn operation<O: Operation>(&mut self) { self.0.register::<O, O::Output>(O::ID); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn sources() -> Result<Vec<(PathBuf, String)>, Box<dyn Error>> {
    let builders = Builders::compile(&Document::schema()).map_err(|errors| errors.iter().join("\n"))?;
    let header = "Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition.";
    let definition = |language, package| builders.render(language, header, package, Version::VERSION).into_iter().collect_vec();
    let library = |language: zirbana_configuration::Language| named(language.library());
    let (operations, protocol) = (operations()?, protocol()?);
    let packages = [
        ("crates/definition/declarations", definition(Language::Rust, "zirbana-declarations")),
        ("crates/definition/resources", library(zirbana_configuration::Language::Rust)),
        ("sdks/dotnet/Zirbana", library(zirbana_configuration::Language::CSharp)),
        ("sdks/dotnet/Zirbana.Definition", definition(Language::CSharp, "Zirbana.Definition")),
        ("sdks/dotnet/Zirbana.Engine", named([("Operations.g.cs", operations.csharp), ("Protocol.g.cs", protocol.csharp)])),
        ("sdks/python/zirbana", definition(Language::Python, "zirbana")),
        ("sdks/python/zirbana/python/zirbana", library(zirbana_configuration::Language::Python)),
        ("sdks/python/zirbana/python/zirbana", named([("operations.py", operations.python), ("_protocol.py", protocol.python)])),
        ("sdks/typescript/zirbana", definition(Language::TypeScript, "zirbana")),
        ("sdks/typescript/zirbana", library(zirbana_configuration::Language::TypeScript)),
        ("sdks/typescript/zirbana", named([("operations.ts", operations.typescript), ("protocol.ts", protocol.typescript)])),
    ];
    Ok(packages.into_iter().flat_map(|(folder, files)| files.into_iter().map(move |(file, source)| (Path::new(folder).join(file), source))).collect())
}

fn named(files: impl IntoIterator<Item = (&'static str, String)>) -> Vec<(PathBuf, String)> { files.into_iter().map(|(file, source)| (file.into(), source)).collect() }

fn operations() -> Result<Sources, Box<dyn Error>> {
    let mut contracts = Contracts(Operations::new::<OperationResult<ResultParameter>, Progress>(PROGRESS_PREFIX));
    contracts.0.template::<Failure<ResultParameter>>();
    contracts.0.template::<DatabaseReport<ResultParameter>>();
    contracts.0.template::<QueueReport<ResultParameter>>();
    each(&mut contracts);
    Ok(contracts.0.render("Inputs, results and progress of engine operations, written by `cargo xtask generate` from their Rust types.")?)
}

fn protocol() -> Result<Sources, Box<dyn Error>> {
    let mut messages = Protocol::new(["CancellationReason", "MissedTimes", "RetryPolicy", "Schedule"]);
    messages.request::<bindings::Initialize>();
    messages.request::<bindings::Request>();
    messages.response::<bindings::Response<'static>>();
    let header = "Messages between this package and the engine's worker, written by `cargo xtask generate` from `crates/messaging/jobs/bindings.rs`.";
    Ok(messages.render(header, &bindings::protocol())?)
}
