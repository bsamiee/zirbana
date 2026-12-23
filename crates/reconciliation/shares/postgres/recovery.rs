use core::num::NonZero;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use itertools::{EitherOrBoth, Itertools};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Connection;
use validated::Validated;

use super::server::{SUPERUSER, admin, refused};
use crate::errors::{RelationRows, ShareFailure};

// --- [SNAPSHOT] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Snapshot<'transaction> {
    pub identity: &'transaction str,
    pub captured: Timestamp,
    pub system: u64,
}

impl Snapshot<'_> {
    pub async fn read<T, E>(port: NonZero<u16>, administrator: &SecretString, database: &str, read: impl for<'snapshot> AsyncFnOnce(Snapshot<'snapshot>) -> Result<T, E>) -> Result<T, E>
    where E: From<ShareFailure> {
        let rejected = refused(SUPERUSER, database);
        let mut connection = admin(port, administrator, database).await?;
        let outcome = async {
            let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await.map_err(&rejected)?;
            let found = sqlx::query_as::<_, (String, jiff_sqlx::Timestamp, i64)>(
                "SELECT pg_catalog.pg_export_snapshot(), pg_catalog.transaction_timestamp(), (pg_catalog.pg_control_system()).system_identifier",
            )
            .fetch_one(&mut *transaction)
            .await
            .map_err(&rejected);
            let outcome = match found {
                Ok((identity, captured, system)) => read(Snapshot { identity: &identity, captured: captured.to_jiff(), system: system.cast_unsigned() }).await,
                Err(source) => Err(E::from(source)),
            };
            let released = transaction.rollback().await.map_err(&rejected);
            outcome.and_then(|value| released.map(|()| value).map_err(E::from))
        }
        .await;
        let closed = connection.close().await.map_err(rejected);
        outcome.and_then(|value| closed.map(|()| value).map_err(E::from))
    }
}

// --- [EVIDENCE] ------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Restored {
    pub relations: usize,
    pub rows: u128,
    pub large_objects: u64,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Header {
    Catalog { large_objects: [u64; 2], extensions: BTreeMap<String, String>, database: BTreeMap<String, Value> },
    Legacy([u64; 2]),
}

impl Header {
    const fn large_objects(&self) -> [u64; 2] {
        match self {
            Self::Catalog { large_objects, .. } | Self::Legacy(large_objects) => *large_objects,
        }
    }
}

struct Inventory {
    header: Header,
    rows: BTreeMap<(String, String), Option<u64>>,
}

pub const INVENTORY: &str = include_str!("recovery.sql");

impl Restored {
    pub fn compare(source: &[u8], restored: &[u8]) -> Result<Self, NEVec<ShareFailure>> {
        let (source, restored) = Validated::from(inventory(source, "source")).map2(Validated::from(inventory(restored, "restored")), |source, restored| (source, restored)).ok()?;
        let source_objects = source.header.large_objects();
        let restored_objects = restored.header.large_objects();
        let large_objects = (source_objects != restored_objects).then_some(ShareFailure::RecoveryObjects { expected: source_objects, actual: restored_objects });
        let catalog = match (&source.header, &restored.header) {
            (Header::Catalog { database, extensions, .. }, Header::Catalog { database: held, extensions: installed, .. }) => {
                let database = mismatches(database.iter(), held.iter()).map(|(setting, expected, actual)| ShareFailure::RecoverySetting {
                    setting: setting.clone(),
                    expected: expected.cloned(),
                    actual: actual.cloned(),
                });
                let extensions = mismatches(extensions.iter(), installed.iter()).map(|(name, expected, actual)| ShareFailure::RecoveryExtension {
                    name: name.clone(),
                    expected: expected.cloned(),
                    actual: actual.cloned(),
                });
                database.chain(extensions).collect()
            }
            (Header::Catalog { .. }, Header::Legacy(_)) => vec![ShareFailure::RecoveryInventory { inventory: "restored catalog" }],
            (Header::Legacy(_), _) => Vec::new(),
        };
        let legacy = matches!(source.header, Header::Legacy(_));
        let restored_rows = restored.rows.iter().filter(|(_, count)| !legacy || count.is_some());
        let relations = mismatches(source.rows.iter(), restored_rows).map(|((schema, relation), expected, actual)| ShareFailure::RecoveryRelation {
            schema: schema.clone(),
            relation: relation.clone(),
            expected: RelationRows::from_count(expected),
            actual: RelationRows::from_count(actual),
        });
        NEVec::try_from_vec(large_objects.into_iter().chain(catalog).chain(relations).collect())
            .map_or_else(|| Ok(Self { relations: source.rows.len(), rows: source.rows.values().copied().flatten().map(u128::from).sum(), large_objects: restored_objects[0] }), Err)
    }
}

fn mismatches<'inventory, K: Ord + 'inventory, V: PartialEq + 'inventory>(
    source: impl Iterator<Item = (&'inventory K, &'inventory V)>,
    restored: impl Iterator<Item = (&'inventory K, &'inventory V)>,
) -> impl Iterator<Item = (&'inventory K, Option<&'inventory V>, Option<&'inventory V>)> {
    source.merge_join_by(restored, |(left, _), (right, _)| left.cmp(right)).filter_map(|entry| match entry {
        EitherOrBoth::Both((key, expected), (_, actual)) => (expected != actual).then_some((key, Some(expected), Some(actual))),
        EitherOrBoth::Left((key, expected)) => Some((key, Some(expected), None)),
        EitherOrBoth::Right((key, actual)) => Some((key, None, Some(actual))),
    })
}

fn inventory(answer: &[u8], inventory: &'static str) -> Result<Inventory, ShareFailure> {
    let mut rows = answer.trim_ascii_end().split(|&byte| byte == b'\n');
    let decode = |source| ShareFailure::RecoveryDecode { inventory, source };
    let header = zirbana::wire::read(rows.next().filter(|line| !line.is_empty()).ok_or(ShareFailure::RecoveryInventory { inventory })?).map_err(decode)?;
    let mut counts = BTreeMap::new();
    for line in rows {
        let (schema, relation, count) = match &header {
            Header::Catalog { .. } => zirbana::wire::read(line),
            Header::Legacy(_) => zirbana::wire::read::<(String, String, u64)>(line).map(|(schema, relation, count)| (schema, relation, Some(count))),
        }
        .map_err(decode)?;
        match counts.entry((schema, relation)) {
            Entry::Vacant(row) => {
                row.insert(count);
            }
            Entry::Occupied(row) => {
                let (namespace, name) = row.key().clone();
                return Err(ShareFailure::RecoveryDuplicate { inventory, schema: namespace, relation: name });
            }
        }
    }
    Ok(Inventory { header, rows: counts })
}
