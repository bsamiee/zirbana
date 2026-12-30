use core::error::Error;
use std::path::PathBuf;
use std::{collections::BTreeMap, io};

use cargo_metadata::MetadataCommand;
use itertools::Itertools;
use zirbana::project::{Document, Version};
use zirbana_bindings::operations::{Operations, Protocol, ResultParameter, Sources};
use zirbana_bindings::{Builders, Language};
use zirbana_deployment::Failure;
use zirbana_deployment::host::progress::Progress;
use zirbana_deployment::requests::queues::{DatabaseReport, QueueReport};
use zirbana_deployment::requests::{Answer, Operation, OperationResult, PROGRESS_PREFIX, Visitor, each};
use zirbana_filesystem::existing;
use zirbana_jobs::bindings;

// --- [VALUES] --------------------------------------------------------------------------

const PACKAGES: [(Language, &str, &str); 4] = [
    (Language::TypeScript, "sdks/typescript/zirbana", "zirbana"),
    (Language::Python, "sdks/python/zirbana", "zirbana"),
    (Language::CSharp, "sdks/dotnet/Zirbana.Definition", "Zirbana.Definition"),
    (Language::Rust, "crates/definition/declarations", "zirbana-declarations"),
];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Changes {
    pub written: BTreeMap<PathBuf, String>,
    pub removed: Vec<PathBuf>,
}

impl Changes {
    pub fn new() -> Result<Self, Box<dyn Error>> {
        let root = MetadataCommand::new().no_deps().exec()?.workspace_root.into_std_path_buf();
        let schema = Document::schema();
        let builders = Builders::compile(&schema).map_err(|errors| errors.iter().join("\n"))?;
        let packages = PACKAGES.map(|(language, folder, name)| {
            let files = builders.render(language, name, Version::VERSION).into_iter().map(|(path, source)| (root.join(folder).join(path), source));
            (language, files.collect::<BTreeMap<_, _>>())
        });
        let removed = packages.iter().map(|(language, files)| obsolete(language.header(), files)).collect::<io::Result<Vec<_>>>()?.concat();
        let shared = shared()?.into_iter().map(|(path, source)| (root.join(path), source));
        let files = packages.into_iter().flat_map(|(_, files)| files).chain(shared);
        let written = files.map(|(path, source)| Ok((existing(fs_err::read(&path))?.as_deref() != Some(source.as_bytes())).then_some((path, source))));
        Ok(Self { written: written.filter_map(io::Result::transpose).collect::<io::Result<_>>()?, removed })
    }

    pub fn apply(&self) -> io::Result<()> {
        self.written.iter().try_for_each(|(path, source)| fs_err::write(path, source))?;
        self.removed.iter().try_for_each(fs_err::remove_file)
    }
}

struct Contracts(Operations<'static>);

impl Visitor for Contracts {
    fn operation<O: Operation>(&mut self) { self.0.register::<O, <O::Answer<'static> as Answer>::Output>(O::ID); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn shared() -> Result<Vec<(&'static str, String)>, Box<dyn Error>> {
    let mut contracts = Contracts(Operations::new::<OperationResult<ResultParameter>, Progress>(PROGRESS_PREFIX));
    contracts.0.template::<Failure<ResultParameter>>();
    contracts.0.template::<DatabaseReport<ResultParameter>>();
    contracts.0.template::<QueueReport<ResultParameter>>();
    each(&mut contracts);
    let Sources { typescript, python, csharp } = contracts.0.render()?;
    let mut messages = Protocol::new(["CancellationReason", "MissedTimes", "RetryPolicy", "Schedule"]);
    messages.request::<bindings::Initialize>();
    messages.request::<bindings::Request>();
    messages.response::<bindings::Response<'static>>();
    let header = "Messages between this package and the engine's worker, written by `cargo xtask generate` from `crates/messaging/jobs/bindings.rs`.";
    let protocol = messages.render(header, &bindings::protocol())?;
    let files = [
        ("crates/definition/resources/connections.rs", zirbana_configuration::Language::Rust.library()),
        ("sdks/dotnet/Zirbana/Connections.g.cs", zirbana_configuration::Language::CSharp.library()),
        ("sdks/typescript/zirbana/connections.ts", zirbana_configuration::Language::TypeScript.library()),
        ("sdks/python/zirbana/python/zirbana/connections.py", zirbana_configuration::Language::Python.library()),
        ("sdks/typescript/zirbana/operations.ts", typescript),
        ("sdks/python/zirbana/python/zirbana/operations.py", python),
        ("sdks/dotnet/Zirbana.Engine/Operations.g.cs", csharp),
        ("sdks/typescript/zirbana/protocol.ts", protocol.typescript),
        ("sdks/python/zirbana/python/zirbana/_protocol.py", protocol.python),
        ("sdks/dotnet/Zirbana.Engine/Protocol.g.cs", protocol.csharp),
    ];
    let clients = zirbana_configuration::Language::Python.client_types().map(|source| ("sdks/python/zirbana/python/zirbana/clients.py", source));
    Ok(files.into_iter().chain(clients).collect())
}

fn obsolete(header: &str, written: &BTreeMap<PathBuf, String>) -> io::Result<Vec<PathBuf>> {
    let folders = written.keys().filter_map(|path| path.parent()).unique();
    let entries = folders.filter_map(|folder| existing(fs_err::read_dir(folder)).transpose()).collect::<io::Result<Vec<_>>>()?.into_iter().flatten();
    let candidates = entries.map(|entry| {
        let entry = entry?;
        let path = entry.path();
        let is_obsolete = entry.file_type()?.is_file() && !written.contains_key(&path) && fs_err::read(&path)?.starts_with(header.as_bytes());
        Ok(is_obsolete.then_some(path))
    });
    candidates.filter_map(io::Result::transpose).collect()
}
