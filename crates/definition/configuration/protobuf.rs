use std::collections::BTreeMap;
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::future::join_all;
use itertools::Itertools;
use prost::Message;
use prost_build::{Config, Module};
use prost_types::compiler::CodeGeneratorResponse;
use protox::{Compiler, prost_reflect::DescriptorPool};
use sha2::{Digest, Sha256};
use walkdir::{DirEntry, WalkDir};
use zirbana_bindings::pascal;

use crate::discovery::{Workspace, compile_protos, first};
use crate::errors::{ProjectError, inaccessible, refused};
use crate::reader::{Language, Reader};
use crate::typescript::extension;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Protos {
    pub(crate) sources: Vec<String>,
    pub(crate) descriptors: DescriptorPool,
    pub(crate) digest: String,
}

impl Protos {
    pub(crate) fn compile(folder: &Path) -> Result<Self, ProjectError> {
        let entries = WalkDir::new(folder).sort_by_file_name().into_iter().filter_ok(|entry| entry.file_type().is_file() && entry.path().extension().is_some_and(|extension| extension == "proto"));
        let files = entries.map_ok(DirEntry::into_path).collect::<Result<Vec<_>, _>>();
        let files = files.map_err(|error| inaccessible(folder)(error.into()))?;
        let broken = |error: protox::Error| refused(&error.file().map_or_else(|| folder.to_owned(), |file| folder.join(file)), format_args!("describes no gRPC service: {error:?}"));
        let mut compiler = Compiler::new([folder]).map_err(broken)?;
        compiler.include_imports(true).include_source_info(true).open_files(files).map_err(broken)?;
        let protos = Self {
            sources: compiler.files().filter(|file| !file.is_import()).map(|file| file.name().to_owned()).collect(),
            descriptors: compiler.descriptor_pool(),
            digest: hex::encode(Sha256::digest(compiler.include_source_info(false).encode_file_descriptor_set())),
        };
        (!protos.services().is_empty()).ok_or_else(|| refused(folder, "holds no `.proto` file with a `service`, so there is nothing to call"))?;
        Ok(protos)
    }

    pub(crate) fn services(&self) -> Vec<Service> {
        let own = self.descriptors.services().filter(|service| self.sources.iter().any(|source| source == service.parent_file().name())).collect_vec();
        let services = own.iter().map(|service| {
            let (name, address) = (service.name().to_owned(), service.full_name().to_owned());
            let (file, is_unique) = (service.parent_file(), own.iter().filter(|other| other.name() == name).count() == 1);
            Service { file: file.name().strip_suffix(".proto").unwrap_or(file.name()).to_owned(), title: if is_unique { name.clone() } else { pascal(&address) }, name, address }
        });
        services.collect()
    }

    pub(crate) fn modules(&self) -> io::Result<BTreeMap<Vec<String>, String>> {
        let mut config = Config::new();
        config.service_generator(tonic_prost_build::configure().build_server(false).build_transport(false).service_generator());
        let files = self.descriptors.file_descriptor_protos().map(|file| (Module::from_protobuf_package_name(file.package()), file.clone()));
        Ok(config.generate(files.collect())?.into_iter().map(|(module, text)| (module.parts().map(str::to_owned).collect(), text)).collect())
    }

    fn request(&self, parameter: String) -> Vec<u8> { Request { sources: self.sources.clone(), parameter, files: self.descriptors.files().map(|file| file.encode_to_vec()).collect() }.encode_to_vec() }
}

pub(crate) struct Service {
    pub(crate) file: String,
    pub(crate) title: String,
    pub(crate) name: String,
    pub(crate) address: String,
}

#[derive(Clone, PartialEq, Message)]
struct Request {
    #[prost(string, repeated, tag = "1")]
    sources: Vec<String>,
    #[prost(string, tag = "2")]
    parameter: String,
    #[prost(bytes = "vec", repeated, tag = "15")]
    files: Vec<Vec<u8>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Workspace<'_> {
    pub(crate) async fn stubs(&self, project: &Path, reader: &Reader, protos: &Protos, environment: &[(&str, String)]) -> Result<Vec<(PathBuf, String)>, ProjectError> {
        let plugins = match reader.language {
            Language::CSharp => return compile_protos(self, project, protos, environment).await,
            Language::Python => vec![("protoc-gen-py", String::new()), ("protoc-gen-connectrpc", String::new())],
            Language::Rust => Vec::new(),
            Language::TypeScript | Language::JavaScript => {
                let (extension, is_unchecked) = (extension(&reader.features), reader.language == Language::JavaScript);
                vec![("protoc-gen-es", format!("target=ts,import_extension={extension},erasable_syntax=true,ts_nocheck={is_unchecked}"))]
            }
        };
        let generating = plugins.into_iter().map(async |(plugin, parameter)| {
            let folders = project.ancestors().take_while(|location| location.starts_with(&self.root)).cartesian_product(["node_modules/.bin", ".venv/bin"]);
            let program = first(folders.map(|(location, folder)| location.join(folder).join(plugin)), Metadata::is_file)?.unwrap_or_else(|| plugin.into());
            let answer = self.run(Command::new(program), &protos.request(parameter), project, "the gRPC generator of its language", &[]).await?;
            let failed = |reason: String| refused(project, format_args!("gets no gRPC client: `{plugin}` {reason}"));
            let CodeGeneratorResponse { error, file, .. } = CodeGeneratorResponse::decode(&*answer).map_err(|error| failed(format!("gave another answer than a plugin: {error}")))?;
            error.filter(|error| !error.is_empty()).map_or(Ok(()), |error| Err(failed(format!("failed: {error}"))))?;
            let files = file.into_iter().map(|file| match Path::new(file.name()).normalize_lexically() {
                Ok(path) if path.is_relative() && path.file_name().is_some() => Ok((path, file.content().to_owned())),
                Ok(_) | Err(_) => Err(failed(format!("names `{}`, which is no file of its own", file.name()))),
            });
            files.collect::<Result<Vec<_>, ProjectError>>()
        });
        let files = join_all(generating).await.into_iter().flatten_ok().collect::<Result<BTreeMap<_, _>, _>>()?;
        Ok(files.into_iter().collect())
    }
}
