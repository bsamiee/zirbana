use core::{fmt::Display, iter};
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::io::{self, Seek, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};

use bytes::Bytes;
use futures::future::{OptionFuture, join_all};
use hex::FromHex;
use itertools::Itertools;
use object::{Endianness, ReadCache, ReadRef};
#[cfg(not(target_vendor = "apple"))]
use object::{elf::ELF_NOTE_GNU, elf::FileHeader64, elf::NT_GNU_BUILD_ID, read::elf::FileHeader, read::elf::ProgramHeader};
#[cfg(target_vendor = "apple")]
use object::{macho::MachHeader64, read::macho::MachHeader};
use oci_spec::image::Arch;
use tokio::process::Command;
use tokio::sync::OnceCell;
use tokio::task::spawn_blocking;
use zirbana::names::Name;
use zirbana::project::Version;
use zirbana_filesystem::{Download, fetch};
use zirbana_machine::facts::architecture;
use zirbana_machine::files::{Content, File, Node, Source};
use zirbana_machine::{Machine, MachineError};

use super::paths::{EngineHome, Location};
use crate::DeploymentError;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const CHECKSUMS: &str = "SHA256SUMS";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Engine {
    pub path: PathBuf,
    pub version: String,
    build: Option<String>,
    executable: Arc<fs_err::File>,
    digest: Arc<OnceLock<[u8; 32]>>,
    checksums: Arc<OnceCell<Bytes>>,
}

impl Engine {
    const ASSETS: &str = "ZIRBANA_ENGINE_ASSETS";
    const SOURCE_BUILD: &str = "0.0.0";

    pub fn read(path: PathBuf) -> io::Result<Self> {
        let executable = fs_err::File::open(&path)?;
        let build = (Version::VERSION == Self::SOURCE_BUILD).then(|| build_id(&executable)).transpose()?;
        let version = build.as_ref().map_or_else(|| Version::VERSION.to_owned(), versioned);
        Ok(Self { path, version, build, executable: Arc::new(executable), digest: Arc::default(), checksums: Arc::default() })
    }

    pub(crate) fn detached(&self, input: &[u8]) -> io::Result<Command> {
        let mut standard_input = tempfile::tempfile()?;
        standard_input.write_all(input)?;
        standard_input.rewind()?;
        let mut command = Command::new(&self.path);
        command.as_std_mut().setsid(true);
        command.stdin(standard_input).stdout(Stdio::null()).stderr(Stdio::null());
        Ok(command)
    }

    pub(crate) async fn release_identity(&self) -> io::Result<String> {
        match option_env!("ENGINE_BUILD_REVISION") {
            Some(revision) => Ok(versioned(format_args!("rev.{revision}"))),
            None => self.identity().await.map(versioned),
        }
    }

    pub(crate) async fn own_release(&self) -> io::Result<Release> {
        let abi = cfg_select! {
            target_env = "musl" => "musl",
            target_env = "gnu" => "gnu",
            _ => env::consts::FAMILY,
        };
        let identity = self.identity().await?;
        Ok(Release::new(format_args!("{}-{}-{abi}", env::consts::ARCH, env::consts::OS), &identity, Asset::File(self.path.clone()), Checksum::Measured(self.clone())))
    }

    pub(crate) async fn release(&self, target: &Name, architecture: &Arch) -> Result<Release, DeploymentError> {
        let Platform { machine: arch, asset } = Platform::linux(target, architecture)?;
        let staged = self.staged(asset);
        let has_assets = env::var_os(Self::ASSETS).is_some();
        let is_portable = cfg!(all(target_os = "linux", target_env = "musl", target_feature = "crt-static")) && arch == env::consts::ARCH;
        if is_portable && !has_assets {
            return Ok(self.own_release().await?);
        }
        let (checksums, file) = if has_assets || fs_err::tokio::try_exists(&staged).await? {
            fs_err::tokio::metadata(&staged).await?;
            (Bytes::from(fs_err::tokio::read(staged.with_file_name(CHECKSUMS)).await?), Asset::File(staged))
        } else {
            let version = Some(Version::VERSION).filter(|version| *version != Self::SOURCE_BUILD);
            let version = version.ok_or_else(|| DeploymentError::refused(target, format!("stage {asset} and {CHECKSUMS} in {}, or use a static build for {arch}-unknown-linux-musl", Self::ASSETS)))?;
            let release = format!("{}/releases/download/v{version}", env!("CARGO_PKG_REPOSITORY"));
            let published = self.checksums.get_or_try_init(async || fetch(&format!("{release}/{CHECKSUMS}")).await.map(Bytes::from));
            (published.await?.clone(), Asset::Download(format!("{release}/{asset}")))
        };
        let listed = str::from_utf8(&checksums).unwrap_or_default().lines().filter_map(|line| line.strip_suffix(asset)?.strip_suffix("  "));
        let sha256 = listed.exactly_one().ok().and_then(|digest| <[u8; 32]>::from_hex(digest).ok());
        let sha256 = sha256.ok_or_else(|| DeploymentError::refused(target, format!("{CHECKSUMS} lists no SHA-256 digest for {asset}")))?;
        Ok(Release::new(format_args!("{arch}-linux-musl"), &hex::encode(sha256), file, Checksum::Listed(sha256)))
    }

    pub(crate) async fn releases(&self, target: &Name, is_required: impl Fn(&str) -> bool) -> Result<BTreeMap<String, Release>, DeploymentError> {
        let reading = Platform::LINUX.into_iter().map(async |platform| {
            let is_shipped = is_required(platform.asset) || fs_err::tokio::try_exists(self.staged(platform.asset)).await?;
            let shipped = is_shipped.then(|| architecture(platform.machine));
            let release = OptionFuture::from(shipped.as_ref().map(|architecture| self.release(target, architecture))).await.transpose()?;
            Ok::<_, DeploymentError>(release.map(|release| (platform.asset.to_owned(), release)))
        });
        join_all(reading).await.into_iter().filter_map(Result::transpose).collect()
    }

    pub(super) fn search_path(&self) -> OsString {
        let path = env::var_os("PATH").unwrap_or_default();
        let is_active = env::var_os("VIRTUAL_ENV").is_some_and(|environment| !environment.is_empty());
        let installed = (!is_active).then(|| fs_err::canonicalize(&self.path).ok()).flatten();
        let virtualenv = installed.as_deref().and_then(Path::parent).filter(|programs| fs_err::exists(programs.with_file_name("pyvenv.cfg")).unwrap_or_default());
        virtualenv.and_then(|programs| env::join_paths(iter::chain([programs.to_path_buf()], env::split_paths(&path))).ok()).unwrap_or(path)
    }

    async fn digest(&self) -> io::Result<[u8; 32]> {
        if let Some(&digest) = self.digest.get() {
            return Ok(digest);
        }
        let (file, digest) = (Arc::clone(&self.executable), Arc::clone(&self.digest));
        spawn_blocking(move || {
            digest
                .get_or_try_init(|| {
                    let mut source = &*file;
                    source.rewind()?;
                    zirbana_filesystem::digest(source)
                })
                .copied()
        })
        .await?
    }

    async fn identity(&self) -> io::Result<String> {
        match &self.build {
            Some(build) => Ok(build.clone()),
            None => self.digest().await.map(hex::encode),
        }
    }

    fn staged(&self, asset: &str) -> PathBuf { env::var_os(Self::ASSETS).map_or_else(|| self.path.with_file_name(asset), |folder| Path::new(&folder).join(asset)) }
}

#[derive(Clone, Copy)]
pub(crate) struct Platform {
    machine: &'static str,
    pub(crate) asset: &'static str,
}

impl Platform {
    const LINUX: [Self; 2] = [Self { machine: "x86_64", asset: "zirbana-linux-x64" }, Self { machine: "aarch64", asset: "zirbana-linux-arm64" }];

    pub(crate) fn linux(target: &Name, wanted: &Arch) -> Result<Self, DeploymentError> {
        Self::LINUX.into_iter().find(|platform| architecture(platform.machine) == *wanted).ok_or_else(|| DeploymentError::refused(target, format!("no engine release for {wanted}")))
    }
}

pub(crate) struct Release {
    pub(crate) version: String,
    asset: Asset,
    checksum: Checksum,
}

impl Release {
    fn new(platform: impl Display, identity: &str, asset: Asset, checksum: Checksum) -> Self { Self { version: versioned(format_args!("{platform}.{identity}")), asset, checksum } }

    pub(crate) async fn sha256(&self) -> io::Result<[u8; 32]> {
        match &self.checksum {
            Checksum::Measured(engine) => engine.digest().await,
            Checksum::Listed(sha256) => Ok(*sha256),
        }
    }

    pub(crate) async fn read(&self) -> Result<Vec<u8>, DeploymentError> {
        let sha256 = self.sha256().await?;
        let path = match &self.asset {
            Asset::Download(url) => return Ok(Download { url, sha256 }.read().await?),
            Asset::File(path) => path.clone(),
        };
        let reading = spawn_blocking(move || {
            let contents = fs_err::read(&path)?;
            (zirbana_filesystem::digest(contents.as_slice())? == sha256).then_some(contents).ok_or_else(|| changed(&path))
        });
        Ok(reading.await.map_err(io::Error::from)??)
    }

    pub(crate) async fn is_installed(&self, machine: &Machine, home: EngineHome<'_>) -> Result<bool, MachineError> { Ok(matches!(self.installed(machine, home).await?, Installed::Current)) }

    pub(crate) async fn install(&self, machine: &Machine, home: EngineHome<'_>) -> Result<(), MachineError> {
        match self.installed(machine, home).await? {
            Installed::Current => return Ok(()),
            Installed::Present => (),
            Installed::Absent => self.place(machine, &home.path(Location::Engine { version: &self.version })).await?,
        }
        machine.place([(home.path(Location::CurrentVersion), Content::Link(self.version.clone().into()))]).await.map(drop)
    }

    pub(crate) async fn place(&self, machine: &Machine, path: &Path) -> Result<(), MachineError> {
        let sha256 = self.sha256().await?;
        let source = match &self.asset {
            Asset::Download(url) => return machine.install(&Download { url, sha256 }, path).await,
            Asset::File(source) => source,
        };
        let is_placed = async || {
            let nodes = machine.observe::<[u8; 32]>([path]).await?;
            Ok::<_, MachineError>(matches!(nodes.get(path), Some(Node::File(File { mode, content, .. })) if is_executable(*mode) && *content == sha256))
        };
        if is_placed().await? {
            return Ok(());
        }
        machine.place([(path, Content::File { source: Source::File(source.clone()), mode: 0o755, .. })]).await?;
        if is_placed().await? {
            return Ok(());
        }
        machine.place([(path, Content::Absent)]).await?;
        Err(changed(source).into())
    }

    async fn installed(&self, machine: &Machine, home: EngineHome<'_>) -> Result<Installed, MachineError> {
        let (current, engine) = (home.path(Location::CurrentVersion), home.path(Location::Engine { version: &self.version }));
        let nodes = machine.observe::<()>([&current, &engine]).await?;
        Ok(match (nodes.get(&engine), nodes.get(&current)) {
            (Some(Node::File(File { mode, .. })), Some(Node::Link { target, .. })) if is_executable(*mode) && target.as_os_str() == self.version.as_str() => Installed::Current,
            (Some(Node::File(File { mode, .. })), _) if is_executable(*mode) => Installed::Present,
            _ => Installed::Absent,
        })
    }
}

enum Checksum {
    Measured(Engine),
    Listed([u8; 32]),
}

enum Asset {
    File(PathBuf),
    Download(String),
}

enum Installed {
    Current,
    Present,
    Absent,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn build_id(mut executable: &fs_err::File) -> io::Result<String> {
    let headers = ReadCache::new(executable);
    let linked = cfg_select! {
        target_vendor = "apple" => mach_uuid(&headers),
        _ => gnu_note(&headers),
    };
    linked.ok().flatten().map_or_else(
        || {
            executable.rewind()?;
            zirbana_filesystem::digest(executable).map(hex::encode)
        },
        Ok,
    )
}

#[cfg(not(target_vendor = "apple"))]
fn gnu_note<'data>(executable: impl ReadRef<'data>) -> object::read::Result<Option<String>> {
    let header = FileHeader64::<Endianness>::parse(executable)?;
    let endian = header.endian()?;
    let notes = header.program_headers(endian, executable)?.iter().filter_map(|segment| segment.notes(endian, executable).transpose());
    let notes = notes.flatten_ok().map(Result::flatten);
    notes.filter_ok(|note| note.name() == ELF_NOTE_GNU && note.n_type(endian) == NT_GNU_BUILD_ID).map_ok(|note| hex::encode(note.desc())).next().transpose()
}

#[cfg(target_vendor = "apple")]
fn mach_uuid<'data>(executable: impl ReadRef<'data>) -> object::read::Result<Option<String>> {
    let header = MachHeader64::<Endianness>::parse(executable, 0)?;
    Ok(header.uuid(header.endian()?, executable, 0)?.map(hex::encode))
}

const fn is_executable(mode: u32) -> bool { mode & 0o555 == 0o555 }

fn versioned(build: impl Display) -> String {
    let version = Version::VERSION;
    let separator = if version.contains('+') { '.' } else { '+' };
    format!("{version}{separator}{build}")
}

fn changed(path: &Path) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, format!("`{}` changed after its checksum was read", path.display())) }
