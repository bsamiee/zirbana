SELECT format('REFRESH MATERIALIZED VIEW %I.%I', n.nspname, c.relname)
FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
WHERE c.relkind = 'm' AND c.relispopulated
ORDER BY c.oid
\gexec
SELECT pg_clear_attribute_stats(schemaname, tablename, attname, inherited) FROM pg_stats WHERE schemaname NOT IN ('pg_catalog', 'information_schema');
SELECT pg_clear_extended_stats(schemaname, tablename, statistics_schemaname, statistics_name, inherited) FROM pg_stats_ext;
ANALYZE;
