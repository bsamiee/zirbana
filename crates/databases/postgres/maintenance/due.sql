with recursive retired(oid, name, source, refreshed) as (
    select c.oid, jsonb_build_object('schema', n.nspname, 'name', c.relname), to_regclass(format('%I.%I', mark #>> '{retired_from,schema}', mark #>> '{retired_from,name}'))::oid, coalesce(mark -> 'refreshed', '[]')
    from pg_description d join pg_class c on d.classoid = 'pg_class'::regclass and c.oid = d.objoid and d.objsubid = 0 join pg_namespace n on n.oid = c.relnamespace
    cross join lateral (select case when d.description is json object then d.description::jsonb end) comment(mark) where mark ? 'retired_from' and not c.relispartition
), retiring(oid) as (
    select to_regclass(format('%I.%I', declared #>> '{0,schema}', declared #>> '{0,name}'))::oid from jsonb_array_elements($1) declared where declared -> 1 ? 'keep' union select source from retired
), readers(source, reader) as (
    select oid, oid from pg_class where relkind = 'm' or oid in (select oid from retiring)
    union
    select r.source, v.oid from readers r join pg_depend d on d.classid = 'pg_rewrite'::regclass and d.refclassid = 'pg_class'::regclass and d.refobjid = r.reader
    join pg_rewrite w on w.oid = d.objid join pg_class v on v.oid = w.ev_class and v.oid <> r.reader and v.relkind in ('v', 'm')
), views(oid, name, is_identified, partitions) as (
    select c.oid, view, exists (select from pg_index where indrelid = c.oid and indisunique and indimmediate and indisvalid and indpred is null and 0 <> all(indkey::int2[])),
           array(select t.oid::regclass from retired t join readers r on (r.source, r.reader) = (t.source, c.oid) where not t.refreshed @> jsonb_build_array(view))
    from pg_class c join pg_namespace n on n.oid = c.relnamespace cross join lateral jsonb_build_object('schema', n.nspname, 'name', c.relname) view
    where c.relkind = 'm' and c.relispopulated and c.oid in (select reader from readers where source in (select oid from retiring))
), outdated(oid, name, partitions) as (
    select oid, name, partitions from views where is_identified and partitions <> '{}'
), work(action, place, oid, relation, statement, needs, obstacle) as (
    select 'refresh', (select count(*) from readers where reader = v.oid), v.oid, v.name,
           format('REFRESH MATERIALIZED VIEW CONCURRENTLY %s; DO %L', v.oid::regclass, format(
               $$BEGIN EXECUTE (SELECT string_agg(format('COMMENT ON TABLE %%s IS %%L', partition, jsonb_set(mark, '{refreshed}', coalesce(mark -> 'refreshed', '[]') || %L)), '; ')
                   FROM unnest(%L::regclass[]) partition CROSS JOIN LATERAL (SELECT obj_description(partition, 'pg_class')::jsonb) comment(mark)); END$$, v.name, v.partitions)),
           array(select o.name from outdated o join readers r on (r.source, r.reader) = (o.oid, v.oid) where o.oid <> v.oid), case when not is_identified then '"missing_index"'::jsonb end
    from views v where not is_identified or oid in (select oid from outdated)
    union all
    select 'drop', 1, oid, name, format('DROP TABLE IF EXISTS %s', oid::regclass), array(select o.name from outdated o where t.oid = any(o.partitions)), null from retired t
    union all
    select 'analyze', 1, c.oid, jsonb_build_object('schema', n.nspname, 'name', c.relname), format('ANALYZE ONLY %s', c.oid::regclass), '{}', null from pg_class c join pg_namespace n on n.oid = c.relnamespace
    cross join lateral (select max(greatest(pg_stat_get_last_analyze_time(relid), pg_stat_get_last_autoanalyze_time(relid))) from pg_partition_tree(c.oid) where isleaf) leaves(analyzed_at)
    where c.relkind = 'p' and leaves.analyzed_at > coalesce(greatest(pg_stat_get_last_analyze_time(c.oid), pg_stat_get_last_autoanalyze_time(c.oid)), '-infinity')
    union all
    select 'vacuum', row_number() over (order by score desc), relid, jsonb_build_object('schema', schemaname, 'name', relname), null, '{}', jsonb_build_object('autovacuum', jsonb_build_object('times', trunc(score)))
    from pg_stat_autovacuum_scores join pg_stat_all_tables using (relid, schemaname, relname) where score >= 2 and relid not in (select relid from pg_stat_progress_vacuum)
        and coalesce(greatest(last_vacuum, last_autovacuum, last_analyze, last_autoanalyze) < now() - 2 * current_setting('autovacuum_naptime')::interval, true)
)
select jsonb_build_object('action', action, 'relation', relation, 'statements', array_remove(array[statement], null), 'needs', needs, 'obstacle', obstacle) from work
order by array_position(array['refresh', 'drop', 'analyze', 'vacuum'], action), place, oid
