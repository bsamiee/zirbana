use core::iter;
use std::collections::BTreeMap;
use std::io;

use sha2::{Digest, Sha256};
use toml::Value;

use crate::prepare;

// --- [VALUES] --------------------------------------------------------------------------

pub const BUSYBOX: &str = "public.ecr.aws/docker/library/busybox:1.37.0@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Catalog {
    Engine,
    Fixtures,
    Toolchains,
}

impl Catalog {
    fn read(self) -> io::Result<BTreeMap<String, Vec<String>>> {
        let catalog = match self {
            Self::Engine => concat!(include_str!("../../../../crates/containers/docker/containers/images.toml"), include_str!("../../../../crates/infrastructure/placement/images.toml")),
            Self::Fixtures => include_str!("images.toml"),
            Self::Toolchains => include_str!("../../../../crates/containers/build/images.toml"),
        };
        let references = |pinned: &Value| iter::chain([pinned], pinned.as_array().into_iter().flatten()).filter_map(Value::as_str).map(str::to_owned).collect();
        Ok(toml::from_str::<BTreeMap<String, Value>>(catalog).map_err(io::Error::other)?.into_iter().map(|(name, pinned)| (name, references(&pinned))).collect())
    }

    pub fn references(self) -> io::Result<Vec<String>> { Ok(self.read()?.into_values().flatten().collect()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn reference(name: &str) -> io::Result<String> {
    let catalogs = [Catalog::Engine, Catalog::Fixtures, Catalog::Toolchains].try_map(Catalog::read)?;
    catalogs.into_iter().find_map(|mut catalog| catalog.remove(name)?.pop()).ok_or_else(|| io::Error::other(format!("no catalog has an image `{name}`")))
}

pub fn pull(references: &[impl AsRef<str>]) -> io::Result<()> {
    let references = || references.iter().map(AsRef::as_ref);
    prepare(format_args!("images.{}", digest(references())), include_str!("images.sh"), references()).map(drop)
}

pub fn image(name: &str) -> io::Result<String> {
    let reference = reference(name)?;
    prepare(format_args!("image.{name}"), include_str!("images.sh"), [&reference])?;
    Ok(reference)
}

pub fn build_image(name: &str, definition: &str, options: &[&str]) -> io::Result<String> {
    const BUILD: &str = r#"
        docker image inspect "$1" >/dev/null 2>&1 && exit
        printf %s "$2" | docker build --progress=plain --tag "$1" "${@:3}" -
        docker image ls --format '{{.Repository}}:{{.Tag}}' "${1%:*}" | while read -r image; do
            ls /tmp/zirbana-tests.*/"$image.lock" >/dev/null 2>&1 || docker image rm "$image"
        done || :"#;
    let reference = format!("{name}:{}", digest(iter::chain([definition], options.iter().copied())));
    prepare(&reference, BUILD, iter::chain([reference.as_str(), definition], options.iter().copied()))?;
    Ok(reference)
}

pub(crate) fn digest<'part>(parts: impl IntoIterator<Item = &'part str>) -> String {
    let digest = parts.into_iter().fold(Sha256::new(), |digest, part| digest.chain_update(part.len().to_be_bytes()).chain_update(part));
    hex::encode(digest.finalize())
}
