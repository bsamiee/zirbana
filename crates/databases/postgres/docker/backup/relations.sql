SET search_path = '';
SET TIME ZONE 'UTC';
SET datestyle = 'ISO, YMD';
SET intervalstyle = 'postgres';
SET extra_float_digits = 3;
SET bytea_output = 'hex';
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
:snapshot;
SELECT format('COMMIT AND CHAIN; %s; SELECT jsonb_agg(jsonb_build_array(name, rows, object, contents)) FROM (%s) counted(name, rows, object, contents)', :'snapshot',
    string_agg(format('SELECT %L, count(*), %L, coalesce(sum(hashtextextended(row_to_json(held.*)::text, 0)::numeric), 0)::text FROM ONLY %s held',
        coalesce(pg_partition_root(oid), oid)::regclass, oid::regclass, oid::regclass), ' UNION ALL '))
FROM (
    SELECT c.oid, row_number() OVER (ORDER BY c.oid) - 1 AS position FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE c.relkind = 'r' AND NOT starts_with(n.nspname, 'pg_') AND n.nspname <> 'information_schema'
) tables WHERE position % :sessions = :session GROUP BY position / (:sessions * 100)
\gexec
