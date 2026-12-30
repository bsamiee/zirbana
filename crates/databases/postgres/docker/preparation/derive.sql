SELECT format('REFRESH MATERIALIZED VIEW %I.%I', n.nspname, c.relname)
FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
WHERE c.relkind = 'm' AND c.relispopulated
ORDER BY c.oid
\gexec
CREATE TEMPORARY VIEW maintained AS
SELECT n.nspname, c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
WHERE n.nspname NOT IN ('pg_catalog', 'information_schema')
    AND (has_table_privilege(c.oid, 'MAINTAIN') OR NOT EXISTS (SELECT FROM pg_depend WHERE classid = 'pg_class'::regclass AND objid = c.oid AND deptype = 'e'));
SELECT pg_clear_attribute_stats(schemaname, tablename, attname, inherited) FROM pg_stats JOIN pg_temp.maintained ON (nspname, relname) = (schemaname, tablename);
SELECT pg_clear_extended_stats(schemaname, tablename, statistics_schemaname, statistics_name, inherited) FROM pg_stats_ext JOIN pg_temp.maintained ON (nspname, relname) = (schemaname, tablename);
DROP VIEW pg_temp.maintained;
ANALYZE;
