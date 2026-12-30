select jsonb_build_object('schema', n.nspname, 'name', c.relname)
from pg_class c join pg_namespace n on n.oid = c.relnamespace
cross join lateral (select max(greatest(pg_stat_get_last_analyze_time(relid), pg_stat_get_last_autoanalyze_time(relid))) from pg_partition_tree(c.oid) where isleaf) leaves(analyzed_at)
where c.relkind = 'p' and leaves.analyzed_at > coalesce(greatest(pg_stat_get_last_analyze_time(c.oid), pg_stat_get_last_autoanalyze_time(c.oid)), '-infinity') order by c.oid
