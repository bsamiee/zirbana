use core::ops::Range;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Deserializer;

use crate::docker::programs::Session;
use crate::errors::PostgresError;
use crate::pgbackrest::Segment;
use crate::replication::Lsn;

// --- [VALUES] --------------------------------------------------------------------------

const COMMITS: &str = r#"
TZ=UTC LC_ALL=C pg_waldump --path="$PGDATA/pg_wal" --timeline="$1" --start="$2" --end="$3" --rmgr=Transaction | gawk '
    match($0, /tx: +([0-9]+), lsn: ([0-9A-F\/]+), .*desc: COMMIT(_PREPARED)? (([0-9]+): )?([0-9-]+) ([0-9:.]+) UTC/, commit) {
        nested = match($0, /subxacts:(( [0-9]+)+)/, list) ? gensub(/ /, ",", "g", list[1]) : ""
        printf "{\"transactions\":[%s%s],\"position\":\"%s\",\"at\":\"%sT%sZ\"}\n", commit[5] ? commit[5] : commit[1], nested, commit[2], commit[6], commit[7]
    }'
"#;

const FIRST: &str = r#"
cd "$PGDATA/pg_wal"
first=
for segment in $(ls --reverse | gawk -v last="$1" 'length == 24 && substr($0, 1, 8) == substr(last, 1, 8) && $0 <= last'); do
    first=$segment
    pg_waldump --path=. --rmgr=Standby "$segment" "$segment" 2>/dev/null | gawk -v oldest="$2" '
        match($0, /nextXid ([0-9]+)/, next_one) && (oldest - next_one[1] + 4294967296) % 4294967296 < 2147483648 { is_earlier = 1 }
        END { exit !is_earlier }' && break
done
echo "$first"
"#;

const CHANGES: &str = r#"
exec 3<&0
LC_ALL=C pg_waldump --path="$PGDATA/pg_wal" --timeline="$1" --start="$2" --end="$3" | gawk '
    BEGIN { while ((getline wanted < "/dev/fd/3") > 0) is_wanted[wanted] }
    match($0, /tx: +([0-9]+),/, transaction) && transaction[1] in is_wanted {
        sub(/desc: CREATE base\//, "rel 1663/")
        for (rest = $0; match(rest, /rel ([0-9]+)\/([0-9]+)\/([0-9]+)/, file); rest = substr(rest, RSTART + RLENGTH)) {
            line = sprintf("{\"transaction\":%s,\"file\":{\"tablespace\":%s,\"database\":%s,\"node\":%s}}", transaction[1], file[1], file[2], file[3])
            if (!is_printed[line]++) print line
        }
    }'
"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "DivergedCommit"))]
#[serde(rename_all = "camelCase")]
pub struct Commit {
    pub transaction: u32,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub position: Lsn,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub at: Timestamp,
    pub tables: BTreeSet<Table>,
    pub unnamed_files: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "ChangedTable"))]
#[display("{database}.{schema}.{name}")]
pub struct Table {
    pub database: String,
    pub schema: String,
    pub name: String,
}

#[derive(Clone, Deserialize)]
struct Committed {
    transactions: Vec<u32>,
    position: Lsn,
    at: Timestamp,
}

#[derive(Clone, Deserialize)]
struct Change {
    transaction: u32,
    file: File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
struct File {
    tablespace: u32,
    database: u32,
    node: u32,
}

#[derive(Deserialize)]
struct Relation {
    file: File,
    schema: String,
    name: String,
    is_catalog: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn within(session: Session<'_>, written: &[(u32, Range<Lsn>)]) -> Result<Vec<Commit>, PostgresError> {
    let read = async |script: &str, timeline: u32, span: Range<Lsn>, input: &[u8]| {
        let [timeline, start, end] = [timeline.to_string(), span.start.to_string(), span.end.to_string()];
        session.run("bash", &["-o", "pipefail", "-ec", script, "bash", &timeline, &start, &end], Some(input)).await
    };
    let reading = written.iter().map(async |(timeline, span)| decoded::<Committed>("pg_waldump", &read(COMMITS, *timeline, span.clone(), &[]).await?));
    let committed = join_all(reading).await.into_iter().collect::<Result<Vec<_>, _>>()?.concat();
    let Some(oldest) = committed.iter().flat_map(|commit| &commit.transactions).min() else { return Ok(Vec::new()) };
    let transactions = committed.iter().flat_map(|commit| &commit.transactions).map(|transaction| format!("{transaction}\n")).join("");
    let reading = written.iter().map(async |(timeline, span)| {
        let entered = Segment { timeline: *timeline, number: Segment::number_of(span.start) };
        let first = session.run("bash", &["-ec", FIRST, "bash", &entered.to_string(), &oldest.to_string()], None).await?;
        let first = String::from_utf8_lossy(&first).trim().parse::<Segment>().map_or(span.start, Segment::start);
        decoded::<Change>("pg_waldump", &read(CHANGES, *timeline, first.min(span.start)..span.end, transactions.as_bytes()).await?)
    });
    let changes = join_all(reading).await.into_iter().collect::<Result<Vec<_>, _>>()?.concat();
    let relations = relations(session, &changes.iter().map(|change| change.file).collect()).await?;
    let files = changes.into_iter().map(|change| (change.transaction, change.file)).into_group_map();
    let commit = |Committed { transactions, position, at }: Committed| {
        let written = transactions.iter().filter_map(|transaction| files.get(transaction)).flatten().filter(|file| file.database != 0).unique();
        let (named, unnamed) = written.partition::<Vec<_>, _>(|&file| relations.contains_key(file));
        let tables = named.into_iter().filter_map(|file| relations.get(file)?.clone()).collect();
        Some(Commit { transaction: *transactions.first()?, position, at, tables, unnamed_files: unnamed.len() })
    };
    Ok(committed.into_iter().filter_map(commit).collect())
}

async fn relations(session: Session<'_>, files: &BTreeSet<File>) -> Result<BTreeMap<File, Option<Table>>, PostgresError> {
    const DATABASES: &[u8] = b"SELECT jsonb_object_agg(oid::text, datname) FROM pg_database WHERE datallowconn";
    let databases = session.read::<BTreeMap<u32, String>>(DATABASES).await?;
    let changed = files.iter().filter_map(|file| Some((databases.get(&file.database)?, file))).into_group_map();
    let naming = changed.into_iter().map(async |(database, files)| {
        let query = format!(
            "SELECT coalesce(jsonb_agg(jsonb_build_object('file', file, 'schema', nspname, 'name', owner.relname, 'is_catalog', nspname IN ('pg_catalog', 'information_schema'))), '[]')
            FROM jsonb_array_elements('{}') file
            CROSS JOIN LATERAL (SELECT pg_filenode_relation((file ->> 'tablespace')::oid, (file ->> 'node')::oid)::oid) relation(oid)
            LEFT JOIN pg_index ON indexrelid = relation.oid
            LEFT JOIN pg_class toasted ON toasted.reltoastrelid = coalesce(indrelid, relation.oid)
            JOIN pg_class owner ON owner.oid = coalesce(toasted.oid, indrelid, relation.oid)
            JOIN pg_namespace ON pg_namespace.oid = owner.relnamespace",
            serde_json::to_string(&files).map_err(io::Error::from)?
        );
        let found = Session { database, ..session }.read::<Vec<Relation>>(query.as_bytes()).await?;
        let table = |Relation { file, schema, name, is_catalog }| (file, (!is_catalog).then(|| Table { database: database.clone(), schema, name }));
        Ok::<_, PostgresError>(found.into_iter().map(table).collect_vec())
    });
    Ok(join_all(naming).await.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect())
}

fn decoded<T: DeserializeOwned>(tool: &'static str, printed: &[u8]) -> Result<Vec<T>, PostgresError> {
    printed.split(|&byte| byte == b'\n').filter(|line| !line.is_empty()).map(|line| PostgresError::decode(tool, Deserializer::from_slice(line))).collect()
}
