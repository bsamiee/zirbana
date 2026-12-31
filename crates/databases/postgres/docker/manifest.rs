use core::{iter, mem};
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
use crate::backup::{ExcludedExtension, Holding, Inventory, Object, Snapshot, VerifiedRestore};
use crate::errors::{NeededExtension, PostgresError};
use crate::server::{identifier, literal};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const DIRECTORY: &str = "/tmp/postgres-snapshot";

const MANIFEST: &str = "postgres-snapshot/manifest.json";

pub(super) const TRANSFER_SETTINGS: &[(&str, &str)] = &[("lc_monetary", "C"), ("synchronous_commit", "local")];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(super) struct Capabilities {
    pub(super) major: u16,
    pub(super) extensions: BTreeSet<String>,
    pub(super) roles: BTreeMap<String, Option<String>>,
    pub(super) databases: BTreeMap<String, Option<String>>,
    pub(super) max_wal_size: u64,
}

impl Capabilities {
    pub(super) const QUERY: &str = "SELECT jsonb_build_object('major', current_setting('server_version_num')::int / 10000, 'max_wal_size', pg_size_bytes(current_setting('max_wal_size')),
        'extensions', (SELECT jsonb_agg(name) FROM pg_available_extensions), 'roles', (SELECT jsonb_object_agg(rolname, shobj_description(oid, 'pg_authid')) FROM pg_roles),
        'databases', (SELECT jsonb_object_agg(datname, shobj_description(oid, 'pg_database')) FROM pg_database))";

    pub(super) const fn beside_wal(&self, bytes: u64) -> u64 { bytes.saturating_add(self.max_wal_size) }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ArchivedDatabase {
    pub snapshot: Snapshot,
    pub major: u16,
    pub bytes: u64,
    pub compressed_bytes: u64,
    pub(super) replica: Replica,
    pub inventory: Inventory,
}

impl ArchivedDatabase {
    pub fn comment(&self) -> Option<&str> { self.replica.comment.as_deref() }

    // --- [EXTENSIONS]

    pub(super) fn narrowed(self, server: &Capabilities) -> Result<Self, PostgresError> {
        let is_recent = server.major >= self.major;
        is_recent.ok_or_else(|| PostgresError::refused("archive", format_args!("needs PostgreSQL {} or later, and the server is PostgreSQL {}", self.major, server.major)))?;
        let (replica, missing) = self.replica.narrowed(&server.extensions)?;
        Ok(Self { replica, ..self }.without(&missing))
    }

    pub(super) fn without(self, missing: &[ReplicaExtension]) -> Self {
        let relations = missing.iter().flat_map(|extension| &extension.relations).collect::<BTreeSet<_>>();
        let is_present = |object: &Object| match object {
            Object::Table(name) | Object::MaterializedView(name) => !relations.contains(name),
            Object::Extension(name) => missing.iter().all(|extension| extension.name != *name),
            Object::LargeObjects | Object::Locale(_) | Object::Sequence(_) | Object::Subscription(_) => true,
        };
        let excluded = missing.iter().map(|ReplicaExtension { name, version, tables, .. }| ExcludedExtension { name: name.clone(), version: version.clone(), tables: tables.clone() });
        let excluded = chain!(self.snapshot.excluded, excluded).collect();
        Self { snapshot: Snapshot { excluded, ..self.snapshot }, inventory: Inventory(self.inventory.0.into_iter().filter(|(object, _)| is_present(object)).collect()), ..self }
    }

    // --- [CONTENTS]

    pub(super) async fn restore(&self, session: Session<'_>, jobs: usize, rows: Option<Session<'_>>) -> Result<VerifiedRestore, PostgresError> {
        let Self { snapshot: Snapshot { excluded, .. }, replica, inventory, .. } = self;
        let settings = [session.settings, &[TRANSFER_SETTINGS]].concat();
        let loading = Session { settings: &settings, ..session };
        loading.psql(replica.preparation(|_| true).as_bytes(), &[]).await?;
        let listed = String::from_utf8_lossy_owned(loading.run("pg_restore", &["--list", DIRECTORY], None).await?);
        let is_missing = |entry: &&str| entry.split_once("; ").is_none_or(|(_, object)| !replica.entries.iter().any(|prefix| object.starts_with(prefix)));
        let is_view = |entry: &&str| entry.splitn(4, ' ').nth(3).is_some_and(|object| object.starts_with("MATERIALIZED VIEW DATA "));
        let (views, objects) = listed.lines().filter(is_missing).partition::<Vec<_>, _>(is_view);
        let parallel = format!("--jobs={jobs}");
        let load = async |entries: Vec<&str>, on_error: &[&str]| {
            let arguments = [&["--dbname=", "--use-list=/dev/stdin", &parallel, "--no-subscriptions", "--no-tablespaces", "--statistics", DIRECTORY], on_error].concat();
            loading.run("pg_restore", &arguments, Some(entries.join("\n").as_bytes())).await
        };
        match rows {
            None => drop(load(objects, &["--exit-on-error"]).await?),
            Some(source) => {
                load(objects.clone(), &["--exit-on-error", "--section=pre-data"]).await?;
                let (settings, omitted) = ([source.settings, &[TRANSFER_SETTINGS]].concat(), exclusions(excluded.iter().map(|extension| &extension.name)));
                let dump = chain!(["pg_dump", "--format=custom", "--compress=none", "--section=data", "--statistics"], omitted.iter().map(String::as_str));
                let dumped = Session { settings: &settings, ..source }.commands().open(dump).await?;
                loading.commands().open(["pg_restore", "--dbname=", "--exit-on-error", "--no-tablespaces", "--statistics"]).await?.success(dumped).await?;
                load(objects, &["--exit-on-error", "--section=post-data"]).await?;
            }
        }
        match load(views, &[]).await {
            Err(PostgresError::Docker(failure)) if matches!(*failure, DockerError::Exited { .. }) => (),
            refreshed => drop(refreshed?),
        }
        let verified = inventory.verify(&session.inventory(jobs, None).await?)?;
        Ok(VerifiedRestore { excluded: excluded.clone(), ..verified })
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
    entries: Vec<String>,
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

    pub(super) fn needed(&self) -> Option<NeededExtension> {
        let objects = NEVec::try_from_vec(self.dependents.clone())?;
        Some(NeededExtension { name: self.name.clone(), version: self.version.clone(), objects })
    }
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

    pub(super) fn narrowed(self, available: &BTreeSet<String>) -> Result<(Self, Vec<ReplicaExtension>), PostgresError> {
        let (extensions, missing) = self.extensions.into_iter().partition::<Vec<_>, _>(|extension| extension.is_creatable(available));
        NEVec::try_from_vec(missing.iter().filter_map(ReplicaExtension::needed).collect()).map_or(Ok(()), |needed| Err(PostgresError::Extensions(needed)))?;
        let entries = chain!(self.entries, missing.iter().flat_map(|extension| extension.entries.iter().cloned())).collect();
        Ok((Self { extensions, entries, ..self }, missing))
    }

    pub(super) fn create_roles(&self, exists: impl Fn(&String) -> bool) -> String {
        let missing = self.roles.iter().filter(|(name, _)| !exists(name)).map(|(_, role)| role);
        missing.clone().map(|role| &role.create).chain(missing.flat_map(|role| &role.finish)).format_with("", |statement, write| write(&format_args!("{statement};\n"))).to_string()
    }

    pub(super) async fn create<'session>(&self, administrator: Session<'session>, target: &'session str, exists: impl Fn(&String) -> bool) -> Result<Session<'session>, PostgresError> {
        let created = format!("{}SELECT format({}, :'target') \\gexec\n", self.create_roles(exists), literal(&self.create));
        administrator.psql(created.as_bytes(), &["-v", &format!("target={target}")]).await?;
        Ok(Session { database: target, ..administrator })
    }

    pub(super) fn preparation(&self, includes: impl Fn(&ReplicaExtension) -> bool) -> String {
        let extensions = self.extensions.iter().filter(|extension| includes(extension)).map(|extension| &extension.create);
        chain!(&self.prepare, extensions, &self.access).join(";\n")
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Session<'_> {
    pub(super) async fn inventory(self, sessions: usize, exported: Option<&str>) -> Result<Inventory, PostgresError> {
        let query = format!("{}{}", transaction(exported), include_str!("manifest/inventory.sql"));
        let (catalog, tables) = join(self.read::<Inventory>(query.as_bytes()), self.count_rows(sessions, &adoption(exported))).await;
        Ok(Inventory(iter::chain(catalog?.0, tables?).collect()))
    }

    async fn count_rows(self, sessions: usize, snapshot: &str) -> Result<impl Iterator<Item = (Object, Holding)> + use<>, PostgresError> {
        let counting = (0..sessions).map(async |session| {
            let variables = format!("\\set sessions {sessions}\n\\set session {session}\n\\set snapshot {}\n", literal(snapshot));
            self.read_lines::<Vec<(String, u64, i128, bool)>>(&[variables.as_bytes(), include_bytes!("manifest/relations.sql")].concat(), &[]).await
        });
        let counted = join_all(counting).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let partitions = counted.into_iter().flatten().flatten().map(|(table, rows, contents, is_supplied)| ((table, is_supplied), (rows, contents)));
        let tables = partitions.into_grouping_map().reduce(|(rows, contents), _, (more, others)| (rows + more, contents + others));
        Ok(tables.into_iter().map(|((table, is_supplied), (rows, contents))| (Object::Table(table), Holding::Rows { rows, contents: contents.to_string(), is_supplied })))
    }
}

pub(super) fn exclusions<'names>(names: impl Iterator<Item = &'names String>) -> Vec<String> { names.map(|name| format!("--exclude-extension={}", identifier(name))).collect() }

pub(super) fn transaction(exported: Option<&str>) -> String { format!("SET search_path = '';\nBEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;\n{};\n", adoption(exported)) }

fn adoption(exported: Option<&str>) -> String { exported.map_or_default(|identity| format!("SET TRANSACTION SNAPSHOT {}", literal(identity))) }
