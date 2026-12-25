SET search_path = '';
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
:snapshot;
SELECT format('COMMIT AND CHAIN; %s; SELECT jsonb_agg(jsonb_build_array(name, rows)) FROM (%s) counted(name, rows)', :'snapshot',
    string_agg(format('SELECT %L, count(*) FROM ONLY %s', coalesce(pg_partition_root(oid), oid)::regclass, oid::regclass), ' UNION ALL '))
FROM (
    SELECT c.oid, row_number() OVER (ORDER BY c.oid) - 1 AS position FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE c.relkind = 'r' AND NOT starts_with(n.nspname, 'pg_') AND n.nspname <> 'information_schema'
) tables WHERE position % :sessions = :session GROUP BY position / (:sessions * 100)
\gexec
