use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use prost::Message;
use prost_build::{Config, Module};
use prost_types::FileDescriptorSet;
use prost_types::compiler::CodeGeneratorResponse;
use protox::Compiler;
use protox::file::{ChainFileResolver, File, FileResolver, GoogleFileResolver};
use sha2::{Digest, Sha256};

use crate::reader::{Language, Reader};
use crate::typescript::SOURCE_IMPORTS;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DESCRIPTORS]

#[derive(Debug, Clone, PartialEq)]
pub struct Protos {
    sources: Vec<String>,
    descriptors: FileDescriptorSet,
    encoded: Vec<u8>,
    digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Service {
    pub file: String,
    pub package: String,
    pub name: String,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ProtoError {
    #[error("the folder holds no `.proto` file")]
    Empty,
    #[error("no file defines a `service`, so there is nothing to call")]
    Uncallable,
    #[error("{0:?}")]
    Compile(protox::Error),
    #[error("the generator failed: {0}")]
    Generator(String),
    #[error("the generator names no file of its own, but `{}`", _0.display())]
    Output(PathBuf),
    #[error("the generator gave no answer in the form of a plugin")]
    Answer(#[from] prost::DecodeError),
    #[error("no Rust can be generated")]
    Rust(#[source] io::Error),
}

struct Sources(BTreeMap<String, String>);

impl FileResolver for Sources {
    fn open_file(&self, name: &str) -> Result<File, protox::Error> { self.0.get(name).ok_or_else(|| protox::Error::file_not_found(name)).and_then(|text| File::from_source(name, text)) }
}

impl Protos {
    pub fn compile(files: BTreeMap<String, String>) -> Result<Self, ProtoError> {
        let sources = files.keys().cloned().collect::<Vec<_>>();
        (!sources.is_empty()).ok_or(ProtoError::Empty)?;
        let mut resolver = ChainFileResolver::new();
        resolver.add(Sources(files));
        resolver.add(GoogleFileResolver::new());
        let mut compiler = Compiler::with_file_resolver(resolver);
        compiler.include_imports(true).include_source_info(true);
        sources.iter().try_for_each(|name| compiler.open_file(name).map(|_| ())).map_err(ProtoError::Compile)?;
        let (descriptors, encoded) = (compiler.file_descriptor_set(), compiler.encode_file_descriptor_set());
        let digest = hex::encode(Sha256::digest(compiler.include_source_info(false).encode_file_descriptor_set()));
        let protos = Self { sources, descriptors, encoded, digest };
        protos.services().next().is_some().ok_or(ProtoError::Uncallable)?;
        Ok(protos)
    }

    pub fn services(&self) -> impl Iterator<Item = Service> {
        let own = self.descriptors.file.iter().filter(|file| self.sources.iter().any(|source| source == file.name()));
        own.flat_map(|file| file.service.iter().map(|service| Service { file: file.name().to_owned(), package: file.package().to_owned(), name: service.name().to_owned() }))
    }

    #[must_use]
    pub fn digest(&self) -> &str { &self.digest }

    // --- [GENERATION]

    pub fn calls(&self, reader: &Reader) -> Result<Vec<Call>, ProtoError> {
        let plugin = |plugin: Plugin, parameter: &str| self.request(parameter).map(|request| Call::Plugin { plugin, request });
        match reader.language {
            Language::TypeScript => {
                let extension = if reader.features.contains(SOURCE_IMPORTS) { "ts" } else { "js" };
                Ok(vec![plugin(Plugin::Es, &format!("target=ts,import_extension={extension},erasable_syntax=true"))?])
            }
            Language::JavaScript => Ok(vec![plugin(Plugin::Es, "target=js+dts,import_extension=js")?]),
            Language::Python => Ok(vec![plugin(Plugin::Python, "")?, plugin(Plugin::ConnectPython, "")?]),
            Language::CSharp => {
                const OPTIONS: [&str; 5] = [
                    "--descriptor_set_in=/dev/stdin",
                    "--csharp_out=.",
                    "--csharp_opt=base_namespace=,file_extension=.g.cs",
                    "--grpc_out=.",
                    "--grpc_opt=no_server,base_namespace=,file_suffix=Grpc.g.cs",
                ];
                let arguments = OPTIONS.map(str::to_owned).into_iter().chain(self.sources.iter().cloned());
                Ok(vec![Call::Compiler { arguments: arguments.collect(), descriptors: self.encoded.clone() }])
            }
            Language::Rust => Ok(Vec::new()),
        }
    }

    pub fn modules(&self) -> Result<BTreeMap<Vec<String>, String>, ProtoError> {
        let mut config = Config::new();
        config.service_generator(tonic_prost_build::configure().build_server(false).build_transport(false).service_generator());
        let files = self.descriptors.file.iter().map(|file| (Module::from_protobuf_package_name(file.package()), file.clone()));
        let modules = config.generate(files.collect()).map_err(ProtoError::Rust)?;
        Ok(modules.into_iter().map(|(module, text)| (module.parts().map(str::to_owned).collect(), text)).collect())
    }

    fn request(&self, parameter: &str) -> Result<Vec<u8>, ProtoError> {
        let EncodedFiles { files } = EncodedFiles::decode(self.encoded.as_slice())?;
        Ok(EncodedRequest { sources: self.sources.clone(), parameter: parameter.to_owned(), files }.encode_to_vec())
    }
}

// --- [CALLS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Plugin { plugin: Plugin, request: Vec<u8> },
    Compiler { arguments: Vec<String>, descriptors: Vec<u8> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
pub enum Plugin {
    #[strum(to_string = "protoc-gen-es")]
    Es,
    #[strum(to_string = "protoc-gen-py")]
    Python,
    #[strum(to_string = "protoc-gen-connectrpc")]
    ConnectPython,
}

impl Plugin {
    pub fn files(response: &[u8]) -> Result<BTreeMap<PathBuf, String>, ProtoError> {
        let CodeGeneratorResponse { error, file, .. } = CodeGeneratorResponse::decode(response)?;
        error.filter(|error| !error.is_empty()).map_or(Ok(()), |error| Err(ProtoError::Generator(error)))?;
        let files = file.into_iter().map(|file| {
            let path = Path::new(file.name()).normalize_lexically().ok().filter(|path| path.is_relative() && path.file_name().is_some());
            Ok((path.ok_or_else(|| ProtoError::Output(file.name().into()))?, file.content().to_owned()))
        });
        files.collect()
    }
}

#[derive(Clone, PartialEq, Message)]
struct EncodedFiles {
    #[prost(bytes = "vec", repeated, tag = "1")]
    files: Vec<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
struct EncodedRequest {
    #[prost(string, repeated, tag = "1")]
    sources: Vec<String>,
    #[prost(string, tag = "2")]
    parameter: String,
    #[prost(bytes = "vec", repeated, tag = "15")]
    files: Vec<Vec<u8>>,
}
