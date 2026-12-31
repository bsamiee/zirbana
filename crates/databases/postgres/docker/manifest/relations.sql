SET search_path = '';
SET TIME ZONE 'UTC';
SET datestyle = 'ISO, YMD';
SET intervalstyle = 'postgres';
SET extra_float_digits = 3;
SET bytea_output = 'hex';
SET lc_monetary = 'C';
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
:snapshot;
SELECT format('COMMIT AND CHAIN; %s; SELECT jsonb_agg(jsonb_build_array(name, rows, contents, is_supplied)) FROM (%s) counted(name, rows, contents, is_supplied)', :'snapshot',
    string_agg(format('SELECT %L, count(*), coalesce(sum(hashtextextended(row_to_json(held)::text, 0)), 0), %L::boolean FROM (SELECT %s FROM ONLY %s) held', root::regclass, is_supplied, columns, oid::regclass), ' UNION ALL '))
FROM (
    SELECT c.oid, root, row_number() OVER (ORDER BY c.oid) - 1 AS position, (
        SELECT string_agg(quote_ident(attname), ', ' ORDER BY attname) FROM pg_attribute WHERE attrelid = c.oid AND attnum > 0 AND NOT attisdropped AND attgenerated = '') AS columns,
        EXISTS (SELECT FROM pg_depend WHERE classid = 'pg_class'::regclass AND objid = root AND refclassid = 'pg_extension'::regclass AND deptype = 'e')
            AND NOT EXISTS (SELECT FROM pg_extension CROSS JOIN unnest(extconfig, extcondition) configured(oid, condition) WHERE configured.oid = root AND condition = '') AS is_supplied
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace CROSS JOIN LATERAL coalesce(pg_partition_root(c.oid), c.oid) root
    WHERE c.relkind = 'r' AND NOT starts_with(n.nspname, 'pg_') AND n.nspname <> 'information_schema'
        AND has_schema_privilege(n.oid, 'USAGE') AND has_table_privilege(c.oid, 'SELECT') AND NOT row_security_active(c.oid)
) tables WHERE position % :sessions = :session GROUP BY position / (:sessions * 100)
\gexec
