with locks as (
    select coalesce(jsonb_object_agg(locktype, jsonb_build_object(
               'waits', waits, 'fastpath_exceeded', fastpath_exceeded, 'wait_microseconds', round(wait_time * 1000)::bigint, 'reset', stats_reset)), '{}'::jsonb) as lock_waits
    from pg_catalog.pg_stat_lock
), maintenance as (
    select count(*) filter (where command in ('REPACK', 'CLUSTER')) as repacks,
           count(*) filter (where command = 'VACUUM FULL') + (select count(*) from pg_catalog.pg_stat_progress_vacuum) as vacuums
    from pg_catalog.pg_stat_progress_repack
),
