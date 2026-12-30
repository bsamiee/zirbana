use core::mem;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::future::{join, join_all};
use itertools::{Itertools, chain};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use serde_json::Deserializer;
use sqlx::{PgConnection, types::Json};
use tar::{Builder, Header};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zirbana_docker::DockerError;

use super::programs::Session;
use crate::backup::{ExcludedExtension, Inventory, Snapshot};
use crate::errors::{NeededExtension, PostgresError};
use crate::server::{identifier, literal};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const DIRECTORY: &str = "/tmp/postgres-snapshot";

const MANIFEST: &str = "postgres-snapshot/manifest.json";

pub(super) const TRANSFER_SETTINGS: &[(&str, &str)] = &[("lc_monetary", "C"), ("synchronous_commit", "local")];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[non_exhaustive]
#[serde(rename_all = "kebab-case")]
pub enum ArchiveReader {
    #[display("PostgreSQL {major} or later with pg_restore, directory format, Zstandard and statistics support")]
    PgRestoreDirectoryZstdStatistics { major: u16 },
}

impl ArchiveReader {
    #[must_use]
    pub const fn major(self) -> u16 {
        let Self::PgRestoreDirectoryZstdStatistics { major } = self;
        major
    }

    fn require(self, available: i32) -> Result<(), PostgresError> {
        let Self::PgRestoreDirectoryZstdStatistics { major } = self;
        (available >= i32::from(major)).ok_or_else(|| PostgresError::refused("archive", format_args!("requires {self}, found PostgreSQL {available}")))
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ArchivedDatabase {
    pub snapshot: Snapshot,
    pub reader: ArchiveReader,
    pub bytes: u64,
    pub compressed_bytes: u64,
    pub(super) replica: Replica,
    pub inventory: Inventory,
}

impl ArchivedDatabase {
    #[must_use]
    pub fn comment(&self) -> Option<&str> { self.replica.comment.as_deref() }

    pub(super) fn excluded(&self, major: i32, available: &BTreeSet<String>) -> Result<BTreeSet<ExcludedExtension>, PostgresError> {
        self.reader.require(major)?;
        Ok(&self.snapshot.excluded | &self.replica.excluded(available)?)
    }

    // --- [TRANSFER]

    pub async fn read(archive: &mut (impl AsyncRead + Unpin)) -> Result<Self, PostgresError> {
        let absent = || PostgresError::refused("archive", "does not begin with a manifest");
        let truncated = |source: io::Error| match source.kind() {
            io::ErrorKind::UnexpectedEof => absent(),
            _ => source.into(),
        };
        let mut header = Header::new_gnu();
        archive.read_exact(header.as_mut_bytes()).await.map_err(truncated)?;
        (header.path_bytes().as_ref() == MANIFEST.as_bytes()).ok_or_else(absent)?;
        let bytes = usize::try_from(header.size()?).map_err(io::Error::other)?;
        let mut manifest = vec![0; bytes.next_multiple_of(header.as_bytes().len())];
        archive.read_exact(&mut manifest).await.map_err(truncated)?;
        manifest.truncate(bytes);
        PostgresError::decode("archive manifest", Deserializer::from_slice(&manifest))
    }

    pub(super) async fn write(&self, archive: &mut (impl AsyncWrite + Unpin)) -> Result<(), PostgresError> {
        let manifest = serde_json::to_vec(self).map_err(io::Error::from)?;
        let (mut header, mut entry) = (Header::new_gnu(), Builder::new(Vec::new()));
        header.set_size(u64::try_from(manifest.len()).map_err(io::Error::other)?);
        header.set_mode(0o600);
        entry.append_data(&mut header, MANIFEST, manifest.as_slice())?;
        Ok(archive.write_all(&mem::take(entry.get_mut())).await?)
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Scope {
    pub(super) is_template: bool = false,
    pub(super) has_settings: bool = true,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Replica {
    pub(super) roles: BTreeMap<String, Role>,
    pub(super) create: String,
    pub(super) prepare: Vec<String>,
    pub(super) extensions: Vec<ReplicaExtension>,
    comment: Option<String>,
    schemas: Vec<u32>,
    access: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct ReplicaExtension {
    pub(super) name: String,
    pub(super) create: String,
    version: String,
    requires: BTreeSet<String>,
    dependents: Vec<String>,
    tables: BTreeSet<String>,
    relations: BTreeSet<String>,
    entries: BTreeSet<String>,
}

impl ReplicaExtension {
    pub(super) fn is_creatable(&self, available: &BTreeSet<String>) -> bool { self.requires.is_subset(available) }
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Role {
    pub(super) comment: Option<String>,
    create: String,
    finish: Vec<String>,
}

impl Replica {
    pub(super) async fn read(connection: &mut PgConnection, Scope { is_template, has_settings }: Scope) -> Result<Self, PostgresError> {
        Ok(sqlx::query_scalar::<_, Json<Self>>(include_str!("manifest/replica.sql")).bind(is_template).bind(has_settings).fetch_one(connection).await?.0)
    }

    pub(super) fn excluded(&self, available: &BTreeSet<String>) -> Result<BTreeSet<ExcludedExtension>, PostgresError> {
        let missing = self.extensions.iter().filter(|extension| !extension.is_creatable(available));
        let needed = missing.clone().filter_map(|extension| {
            let objects = NEVec::try_from_vec(extension.dependents.clone())?;
            Some(NeededExtension { name: extension.name.clone(), version: extension.version.clone(), objects })
        });
        NEVec::try_from_vec(needed.collect()).map_or(Ok(()), |needed| Err(PostgresError::Extensions(needed)))?;
        Ok(missing.map(|ReplicaExtension { name, version, tables, .. }| ExcludedExtension { name: name.clone(), version: version.clone(), tables: tables.clone() }).collect())
    }

    pub(super) fn included(&self, inventory: Inventory, excluded: &BTreeSet<ExcludedExtension>) -> Inventory {
        let relations = self.without(excluded).flat_map(|extension| &extension.relations).collect::<BTreeSet<_>>();
        Inventory {
            relations: inventory.relations.into_iter().filter(|(name, _)| !relations.contains(name)).collect(),
            extensions: inventory.extensions.into_iter().filter(|(name, _)| !is_excluded(excluded, name)).collect(),
            views: inventory.views.into_iter().filter(|(name, _)| !relations.contains(name)).collect(),
            ..inventory
        }
    }

    fn without(&self, excluded: &BTreeSet<ExcludedExtension>) -> impl Iterator<Item = &ReplicaExtension> { self.extensions.iter().filter(|extension| is_excluded(excluded, &extension.name)) }

    pub(super) fn create_roles(&self, existing: &BTreeSet<String>) -> String {
        let missing = self.roles.iter().filter(|(name, _)| !existing.contains(*name)).map(|(_, role)| role);
        missing.clone().map(|role| &role.create).chain(missing.flat_map(|role| &role.finish)).format_with("", |statement, write| write(&format_args!("{statement};\n"))).to_string()
    }

    pub(super) async fn create<'session>(&self, administrator: Session<'session>, target: &'session str, existing: &BTreeSet<String>) -> Result<Session<'session>, PostgresError> {
        let created = format!("{}SELECT format({}, :'target') \\gexec\n", self.create_roles(existing), literal(&self.create));
        administrator.psql(created.as_bytes(), &["-v", &format!("target={target}")]).await?;
        Ok(Session { database: target, ..administrator })
    }

    pub(super) fn preparation(&self, includes: impl Fn(&ReplicaExtension) -> bool) -> String {
        let extensions = self.extensions.iter().filter(|extension| includes(extension)).map(|extension| &extension.create);
        chain!(&self.prepare, extensions, &self.access).join(";\n")
    }

    pub(super) async fn load(&self, session: Session<'_>, jobs: usize, excluded: &BTreeSet<ExcludedExtension>, rows: Option<Session<'_>>) -> Result<(), PostgresError> {
        let settings = [session.settings, &[TRANSFER_SETTINGS]].concat();
        let session = Session { settings: &settings, ..session };
        session.psql(self.preparation(|extension| !is_excluded(excluded, &extension.name)).as_bytes(), &[]).await?;
        let listed = String::from_utf8_lossy_owned(session.run("pg_restore", &["--list", DIRECTORY], None).await?);
        let present = self.schemas.iter().map(|oid| format!("2615 {oid} SCHEMA ")).chain(self.without(excluded).flat_map(|extension| extension.entries.iter().cloned())).collect_vec();
        let is_missing = |entry: &&str| entry.split_once("; ").is_none_or(|(_, object)| !present.iter().any(|prefix| object.starts_with(prefix)));
        let is_view = |entry: &&str| entry.splitn(4, ' ').nth(3).is_some_and(|object| object.starts_with("MATERIALIZED VIEW DATA "));
        let (views, objects) = listed.lines().filter(is_missing).partition::<Vec<_>, _>(is_view);
        let parallel = format!("--jobs={jobs}");
        let load = async |entries: Vec<&str>, on_error: &[&str]| {
            let arguments = [&["--dbname=", "--use-list=/dev/stdin", &parallel, "--no-subscriptions", "--no-tablespaces", "--statistics", DIRECTORY], on_error].concat();
            session.run("pg_restore", &arguments, Some(entries.join("\n").as_bytes())).await
        };
        match rows {
            None => drop(load(objects, &["--exit-on-error"]).await?),
            Some(source) => {
                load(objects.clone(), &["--exit-on-error", "--section=pre-data"]).await?;
                let (sent, received) = (["--format=custom", "--compress=none", "--section=data", "--statistics"], ["--dbname=", "--exit-on-error", "--no-tablespaces", "--statistics"]);
                let (settings, omitted) = ([source.settings, &[TRANSFER_SETTINGS]].concat(), exclusions(excluded));
                let sent = sent.into_iter().chain(omitted.iter().map(String::as_str)).collect_vec();
                Session { settings: &settings, ..source }.pipe(("pg_dump", &sent), session, ("pg_restore", &received)).await?;
                load(objects, &["--exit-on-error", "--section=post-data"]).await?;
            }
        }
        match load(views, &[]).await {
            Err(PostgresError::Docker(failure)) if matches!(*failure, DockerError::Exited { .. }) => Ok(()),
            refreshed => refreshed.map(drop),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Session<'_> {
    pub(super) async fn inventory(self, sessions: usize, exported: Option<&str>) -> Result<Inventory, PostgresError> {
        let query = format!("{}{}", transaction(exported), include_str!("manifest/inventory.sql"));
        let (catalog, relations) = join(self.read::<Inventory>(query.as_bytes()), self.count_rows(sessions, &adoption(exported))).await;
        Ok(Inventory { relations: relations?, ..catalog? })
    }

    pub(super) async fn capabilities(self) -> Result<(i32, BTreeSet<String>), PostgresError> {
        self.read(b"SELECT jsonb_build_array(current_setting('server_version_num')::int / 10000, (SELECT jsonb_agg(name) FROM pg_available_extensions))").await
    }

    async fn count_rows(self, sessions: usize, snapshot: &str) -> Result<BTreeMap<String, (u64, String)>, PostgresError> {
        let counting = (0..sessions).map(async |session| {
            let variables = format!("\\set sessions {sessions}\n\\set session {session}\n\\set snapshot {}\n", literal(snapshot));
            self.read_lines::<Vec<(String, u64, i128)>>(&[variables.as_bytes(), include_bytes!("manifest/relations.sql")].concat(), &[]).await
        });
        let counted = join_all(counting).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let partitions = counted.into_iter().flatten().flatten().map(|(relation, rows, contents)| (relation, (rows, contents)));
        let relations = partitions.into_grouping_map().reduce(|(rows, contents), _, (more, others)| (rows + more, contents + others));
        Ok(relations.into_iter().map(|(relation, (rows, contents))| (relation, (rows, contents.to_string()))).collect())
    }
}

fn is_excluded(excluded: &BTreeSet<ExcludedExtension>, extension: &str) -> bool { excluded.iter().any(|ExcludedExtension { name, .. }| name == extension) }

pub(super) fn exclusions(excluded: &BTreeSet<ExcludedExtension>) -> Vec<String> { excluded.iter().map(|extension| format!("--exclude-extension={}", identifier(&extension.name))).collect() }

pub(super) fn transaction(exported: Option<&str>) -> String { format!("SET search_path = '';\nBEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;\n{};\n", adoption(exported)) }

fn adoption(exported: Option<&str>) -> String { exported.map_or_default(|identity| format!("SET TRANSACTION SNAPSHOT {}", literal(identity))) }
