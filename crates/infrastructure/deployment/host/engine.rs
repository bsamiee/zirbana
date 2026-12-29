use core::fmt::Display;
use std::collections::BTreeMap;
use std::io::{self, Seek};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::{env, sync::Arc, sync::OnceLock};

use futures::future::{OptionFuture, join_all};
use hex::FromHex;
use itertools::Itertools;
use oci_spec::image::Arch;
use tokio::sync::OnceCell;
use tokio::task::spawn_blocking;
use zirbana::names::Name;
use zirbana::project::Version;
use zirbana_filesystem::Download;
use zirbana_machine::commands::Privilege;
use zirbana_machine::facts::architecture;
use zirbana_machine::files::{Content, File, Node};
use zirbana_machine::{Machine, MachineError};

use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const ASSETS: &str = "ZIRBANA_ENGINE_ASSETS";
pub(crate) const CHECKSUMS: &str = "SHA256SUMS";
const SOURCE_BUILD: &str = "0.0.0";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Platform {
    machine: &'static str,
    pub(crate) asset: &'static str,
}

impl Platform {
    const LINUX: [Self; 2] = [Self { machine: "x86_64", asset: "zirbana-linux-x64" }, Self { machine: "aarch64", asset: "zirbana-linux-arm64" }];

    pub(crate) fn linux(target: &Name, wanted: &Arch) -> Result<Self, DeploymentError> {
        Self::LINUX.into_iter().find(|platform| architecture(platform.machine) == *wanted).ok_or_else(|| unsupported(target, format!("no engine release for {wanted}")))
    }
}

#[derive(Debug, Clone)]
pub struct Engine {
    pub path: PathBuf,
    pub version: String,
    executable: Arc<fs_err::File>,
    digest: Arc<OnceLock<[u8; 32]>>,
    checksums: Arc<OnceCell<Vec<u8>>>,
}

impl Engine {
    pub fn read(path: PathBuf) -> io::Result<Self> {
        let executable = Arc::new(fs_err::File::open(&path)?);
        let version = match Version::VERSION {
            SOURCE_BUILD => {
                let file = executable.metadata()?;
                format!("{SOURCE_BUILD}+{:x}.{:x}.{:x}", file.ino(), file.mtime(), file.mtime_nsec())
            }
            released => released.to_owned(),
        };
        Ok(Self { path, version, executable, digest: Arc::default(), checksums: Arc::default() })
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

    pub(crate) async fn release_identity(&self) -> io::Result<String> {
        match option_env!("ENGINE_BUILD_REVISION") {
            Some(revision) => Ok(versioned(format_args!("rev.{revision}"))),
            None => Ok(versioned(hex::encode(self.digest().await?))),
        }
    }

    pub(crate) async fn own_release(&self) -> io::Result<Release> {
        let abi = cfg_select! {
            target_env = "musl" => "musl",
            target_env = "gnu" => "gnu",
            _ => env::consts::FAMILY,
        };
        let sha256 = self.digest().await?;
        Ok(Release::new(format_args!("{}-{}-{abi}", env::consts::ARCH, env::consts::OS), sha256, Source::File(self.path.clone())))
    }

    pub(crate) async fn release(&self, machine: &Machine, target: &Name, architecture: &Arch) -> Result<Release, DeploymentError> {
        let Platform { machine: arch, asset } = Platform::linux(target, architecture)?;
        let staged = self.staged(asset);
        let has_assets = env::var_os(ASSETS).is_some();
        let is_portable = cfg!(all(target_os = "linux", target_env = "musl", target_feature = "crt-static")) && arch == env::consts::ARCH;
        if is_portable && !has_assets {
            return Ok(self.own_release().await?);
        }
        let (checksums, source) = if has_assets || fs_err::tokio::try_exists(&staged).await? {
            fs_err::tokio::metadata(&staged).await?;
            (fs_err::tokio::read(staged.with_file_name(CHECKSUMS)).await?, Source::File(staged))
        } else {
            let version = Some(Version::VERSION).filter(|version| *version != SOURCE_BUILD);
            let version = version.ok_or_else(|| unsupported(target, format!("stage {asset} and {CHECKSUMS} in {ASSETS}, or use a static build for {arch}-unknown-linux-musl")))?;
            let release = format!("{}/releases/download/v{version}", env!("CARGO_PKG_REPOSITORY"));
            let reading = self
                .checksums
                .get_or_try_init(async || machine.exec(["curl", "--fail", "--silent", "--show-error", "--location", "--", &format!("{release}/{CHECKSUMS}")], &[], Privilege::User).await);
            (reading.await?.clone(), Source::Download(format!("{release}/{asset}")))
        };
        let listed = str::from_utf8(&checksums).unwrap_or_default().lines().filter_map(|line| line.strip_suffix(asset)?.strip_suffix("  "));
        let digest = listed.exactly_one().ok().and_then(|digest| <[u8; 32]>::from_hex(digest).ok());
        let digest = digest.ok_or_else(|| unsupported(target, format!("{CHECKSUMS} lists no SHA-256 digest for {asset}")))?;
        Ok(Release::new(format_args!("{arch}-linux-musl"), digest, source))
    }

    pub(crate) async fn releases(&self, machine: &Machine, target: &Name, is_required: impl Fn(&str) -> bool) -> Result<BTreeMap<String, Release>, DeploymentError> {
        let reading = Platform::LINUX.into_iter().map(async |platform| {
            let is_shipped = is_required(platform.asset) || fs_err::tokio::try_exists(self.staged(platform.asset)).await?;
            let shipped = is_shipped.then(|| architecture(platform.machine));
            let release = OptionFuture::from(shipped.as_ref().map(|architecture| self.release(machine, target, architecture))).await.transpose()?;
            Ok::<_, DeploymentError>(release.map(|release| (platform.asset.to_owned(), release)))
        });
        join_all(reading).await.into_iter().filter_map(Result::transpose).collect()
    }

    fn staged(&self, asset: &str) -> PathBuf { env::var_os(ASSETS).map_or_else(|| self.path.with_file_name(asset), |folder| Path::new(&folder).join(asset)) }
}

pub(crate) struct Release {
    pub(crate) version: String,
    pub(crate) sha256: [u8; 32],
    source: Source,
}

enum Source {
    File(PathBuf),
    Download(String),
}

impl Release {
    fn new(platform: impl Display, sha256: [u8; 32], source: Source) -> Self { Self { version: versioned(format_args!("{platform}.{}", hex::encode(sha256))), sha256, source } }

    pub(crate) async fn read(&self) -> Result<Vec<u8>, DeploymentError> {
        let (path, sha256) = match &self.source {
            Source::Download(url) => return Download { url, sha256: self.sha256 }.read().await.map_err(|error| DeploymentError::foreign(FailureClass::Unavailable, error)),
            Source::File(path) => (path.clone(), self.sha256),
        };
        let reading = spawn_blocking(move || {
            let contents = fs_err::read(&path)?;
            (zirbana_filesystem::digest(contents.as_slice())? == sha256).then_some(contents).ok_or_else(|| changed(&path))
        });
        Ok(reading.await.map_err(io::Error::from)??)
    }

    pub(crate) async fn is_at(&self, path: &Path, machine: &Machine, privilege: Privilege) -> Result<bool, MachineError> {
        let nodes = machine.observe::<[u8; 32]>([path], privilege).await?;
        Ok(matches!(nodes.get(path), Some(Node::File(File { mode, content, .. })) if mode & 0o555 == 0o555 && *content == self.sha256))
    }

    pub(crate) async fn place(&self, machine: &Machine, path: &Path, privilege: Privilege) -> Result<(), MachineError> {
        match &self.source {
            _ if self.is_at(path, machine, privilege).await? => Ok(()),
            Source::Download(url) => machine.install(&Download { url, sha256: self.sha256 }, path, privilege).await,
            Source::File(source) => {
                machine.place([(path, Content::File { source: zirbana_machine::files::Source::File(source.clone()), mode: 0o755, .. })], privilege).await?;
                Ok(self.is_at(path, machine, privilege).await?.ok_or_else(|| changed(source))?)
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn versioned(build: impl Display) -> String {
    let version = Version::VERSION;
    let separator = if version.contains('+') { '.' } else { '+' };
    format!("{version}{separator}{build}")
}

fn changed(path: &Path) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, format!("`{}` changed after its checksum was read", path.display())) }

fn unsupported(target: &Name, reason: String) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason } }
