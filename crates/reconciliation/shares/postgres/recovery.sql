BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
\if :{?snapshot}
SET TRANSACTION SNAPSHOT :'snapshot';
\endif

SELECT pg_catalog.json_build_array(
    (SELECT pg_catalog.count(*) FROM pg_catalog.pg_largeobject_metadata),
    (SELECT pg_catalog.count(*) FROM pg_catalog.pg_largeobject)
);

SELECT pg_catalog.format(
    'SELECT pg_catalog.json_build_array(%L::text, %L::text, pg_catalog.count(*)) FROM ONLY %I.%I',
    n.nspname, c.relname, n.nspname, c.relname
)
FROM pg_catalog.pg_class c
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
WHERE (c.relkind = 'r' OR (c.relkind = 'm' AND c.relispopulated))
    AND NOT pg_catalog.starts_with(n.nspname, 'pg_')
    AND n.nspname <> 'information_schema'
ORDER BY n.nspname, c.relname
\gexec

COMMIT;
