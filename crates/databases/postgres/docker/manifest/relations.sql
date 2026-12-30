SET search_path = '';
SET TIME ZONE 'UTC';
SET datestyle = 'ISO, YMD';
SET intervalstyle = 'postgres';
SET extra_float_digits = 3;
SET bytea_output = 'hex';
SET lc_monetary = 'C';
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
:snapshot;
SELECT format('COMMIT AND CHAIN; %s; SELECT jsonb_agg(jsonb_build_array(name, rows, contents)) FROM (%s) counted(name, rows, contents)', :'snapshot',
    string_agg(format('SELECT %L, count(*), coalesce(sum(hashtextextended(row_to_json(held)::text, 0)), 0) FROM (SELECT %s FROM ONLY %s) held',
        coalesce(pg_partition_root(oid), oid)::regclass, columns, oid::regclass), ' UNION ALL '))
FROM (
    SELECT c.oid, row_number() OVER (ORDER BY c.oid) - 1 AS position, (
        SELECT string_agg(quote_ident(attname), ', ' ORDER BY attname) FROM pg_attribute WHERE attrelid = c.oid AND attnum > 0 AND NOT attisdropped AND attgenerated = '') AS columns
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE c.relkind = 'r' AND NOT starts_with(n.nspname, 'pg_') AND n.nspname <> 'information_schema'
        AND has_schema_privilege(n.oid, 'USAGE') AND has_table_privilege(c.oid, 'SELECT') AND NOT row_security_active(c.oid)
) tables WHERE position % :sessions = :session GROUP BY position / (:sessions * 100)
\gexec
