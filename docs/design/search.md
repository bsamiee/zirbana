# [SEARCH]

Search index category: what an app's search request gives, its member inside PostgreSQL, its forms, its backup, restore, and upgrade, and why no search store apart serves it.

## [01]-[CATEGORY]

Search index is a category of its own, and PostgreSQL fills it inside the requesting app's own database:
- `postgres({ extensions: ['pg_textsearch'] })` creates `pg_textsearch` in that request's database, and the app's index is a `bm25` index there
- Its share is the BM25 index the app's structure folder states, over `text` columns or expressions of its own tables
- Its properties are its database's, since queries reach the index through that database's `URL` and `POOL_URL`
- Marketplace listings, a tenant product's records, an AI product's retrieval, and a shop's catalog each search rows their own database holds

Its interface is SQL of `pg_textsearch`:
- `CREATE INDEX <name> ON <table> USING bm25 (<column>) WITH (text_config = '<configuration>')` builds an index over one text column or expression
- `ORDER BY <column> <@> '<query>' LIMIT <k>` ranks rows by BM25 and returns the top `k`, pushed into the index by Block-Max WAND
- Boolean and phrase queries filter inside the index since 1.5, and ranked Boolean filters push down since 1.6.0
- `text_config` names a PostgreSQL text search configuration, so stemming and stop words are the server's own

## [02]-[MEMBER]

PostgreSQL with `pg_textsearch` 1.6.0 is the category's default and sole member:
- `pg_textsearch` is Tiger Data's extension under the PostgreSQL License, supporting PostgreSQL 17, 18, and 19
- PGDG builds `postgresql-19-pg-textsearch` 1.6.0 for amd64 and arm64, and the member's image installs it
- It takes `pg_textsearch` in `shared_preload_libraries`, which every instance preloads from its first start, so a database creates it later with no restart
- BM25 scores by term frequency, document length, and how rare a term is across the table, where PostgreSQL's own `ts_rank` holds no corpus statistics
- Its index is transactional with the rows it covers, so a committed row is searchable at once and a rolled-back one never is

Products the category refuses as members, each by what it does:

| [INDEX] | [PRODUCT]                   | [REASON]                                                                                |
| :-----: | :-------------------------- | :-------------------------------------------------------------------------------------- |
|  [01]   | ParadeDB `pg_search`        | AGPL-3.0, and no release builds for 19                                                  |
|  [02]   | Neon `lakebase_text`        | Neon's own, a `lakebase_bm25` index over `tsvector` with no package outside Neon        |
|  [03]   | Valkey Search               | Grows Valkey's image from 199 to 524 MB, runs no forkless save, and holds no app's rows |
|  [04]   | Meilisearch, OpenSearch     | Second store an app copies its rows into, with no transaction and a backup of its own   |
|  [05]   | PostgreSQL `tsvector` alone | `ts_rank` holds no global statistics, so its scores degrade as a table grows            |

## [03]-[FORMS]

Search index takes its relational request's form wherever that form's vendor holds `pg_textsearch`, else its member's self-hosted form:

| [INDEX] | [FORM]              | [HOLDS]                                                            |
| :-----: | :------------------ | :----------------------------------------------------------------- |
|  [01]   | `machine`           | Member's image, preloaded                                          |
|  [02]   | `cluster`           | Member's image as a StatefulSet, preloaded                         |
|  [03]   | `neon.postgres()`   | None: Neon runs `lakebase_text`, so its instance stays self-hosted |
|  [04]   | `google.postgres()` | Cloud SQL's `pg_textsearch` at a major Cloud SQL serves, preloaded |

- Instances holding a request that lists `pg_textsearch` under `neon.postgres()` run self-hosted, and `plan` prints that fact
- Cloud SQL runs `pg_textsearch` from PostgreSQL 17 under flag `cloudsql.enable_pg_textsearch` and serves no major past 18, so search there holds where its relational form serves the major
- AlloyDB holds `pg_textsearch` 1.3, and Tiger Cloud and Azure HorizonDB 1.5.1, none on 19 and none a form of the catalog
- Cloud SQL serves it under Google's module, which a machine vendor already brings, so the form adds no vendor
- Moves between forms keep every `bm25` index, since its relational form's move carries its database's structure and rows

## [04]-[BACKUP_RESTORE_AND_UPGRADE]

- Indexes back up with their database, by its relational form's WAL archive and full backups, and restore with it to the same point
- Indexes hold no state apart from their table, so a restore never meets an index behind its rows
- Major upgrades of its instance reindex each `bm25` index with the full-text, `pg_trgm`, and `fuzzystrmatch` ones
- Raised `pg_textsearch` releases arrive with the member's image, as every extension's do
