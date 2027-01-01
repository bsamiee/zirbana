with recursive retired(oid, source, refreshed) as (
    select oid, to_regclass(mark ->> 'retired_from')::oid, mark -> 'refreshed' from pg_description join pg_class on classoid = 'pg_class'::regclass and oid = objoid and objsubid = 0
    cross join lateral (select case when description is json object then description::jsonb end) comment(mark) where mark ? 'retired_from' and not relispartition
), retiring(oid) as (
    select to_regclass(declared ->> 0)::oid from jsonb_array_elements($1) declared where declared -> 1 ? 'keep' union select source from retired
), reader(source, oid) as (
    select oid, oid from pg_class where relkind = 'm' or oid in (select oid from retiring)
    union
    select source, ev_class from reader join pg_depend on classid = 'pg_rewrite'::regclass and refclassid = 'pg_class'::regclass and refobjid = reader.oid
    join pg_rewrite w on w.oid = objid where ev_type = '1' and ev_class <> reader.oid
), view(oid, is_identified, partitions) as (
    select oid, exists (select from pg_index where indrelid = oid and indisunique and indimmediate and indisvalid and indpred is null and 0 <> all(indkey::int2[])),
           array(select retired.oid::regclass from retired join reader using (source) where reader.oid = v.oid and not refreshed ? v.oid::regclass::text)
    from pg_class v where relkind = 'm' and relispopulated and oid in (select oid from reader where source in (select oid from retiring))
), stale as (
    select * from view where is_identified and partitions <> '{}'
), work(place, action, rank, oid, statement, needs, obstacle) as (
    select 1, 'refresh', 0, oid, null, '{}'::regclass[], '"missing_index"'::jsonb from view where not is_identified
    union all
    select 1, 'refresh', (select count(*) from reader where oid = stale.oid), oid, format('REFRESH MATERIALIZED VIEW CONCURRENTLY %s; DO %L', oid::regclass, format(
               $$BEGIN EXECUTE (SELECT string_agg(format('COMMENT ON TABLE %%s IS %%L', partition, jsonb_insert(mark, '{refreshed, -1}', to_jsonb(%L::text), true)), '; ')
                   FROM unnest(%L::regclass[]) partition CROSS JOIN LATERAL CAST(obj_description(partition, 'pg_class') AS jsonb) mark); END$$, oid::regclass, partitions)),
           array(select source::regclass from reader join stale earlier on earlier.oid = source where reader.oid = stale.oid and source <> stale.oid), null from stale
    union all
    select 2, 'drop', 0, oid, format('DROP TABLE IF EXISTS %s', oid::regclass), array(select stale.oid::regclass from stale where retired.oid = any(partitions)), null from retired
    union all
    select 3, 'analyze', 0, oid, format('ANALYZE ONLY %s', oid::regclass), '{}', null from pg_class cross join lateral (
        select max(greatest(pg_stat_get_last_analyze_time(relid), pg_stat_get_last_autoanalyze_time(relid))) from pg_partition_tree(oid) where isleaf) leaves(analyzed_at)
    where relkind = 'p' and analyzed_at > coalesce(greatest(pg_stat_get_last_analyze_time(oid), pg_stat_get_last_autoanalyze_time(oid)), '-infinity')
    union all
    select 4, 'vacuum', -score, relid, null, '{}', jsonb_build_object('autovacuum', jsonb_build_object('times', trunc(score)))
    from pg_stat_autovacuum_scores join pg_stat_all_tables using (relid) where score >= 2 and (do_vacuum or do_analyze or for_wraparound)
        and not exists (select from pg_stat_progress_vacuum running where datid = current_database()::regdatabase and running.relid = pg_stat_all_tables.relid)
        and coalesce(greatest(last_vacuum, last_autovacuum, last_analyze, last_autoanalyze) < now() - 2 * current_setting('autovacuum_naptime')::interval, true)
)
select json_object('action': action, 'relation': format('%s.%I', relnamespace::regnamespace, relname), 'statements': json_array(statement), 'needs': needs, 'obstacle': obstacle)
from work join pg_class using (oid) order by place, rank, oid
