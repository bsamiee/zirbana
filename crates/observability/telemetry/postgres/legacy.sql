with locks as (select '{}'::jsonb as lock_waits), maintenance as (
    select count(*) filter (where command in ('REPACK', 'CLUSTER')) as repacks,
           count(*) filter (where command = 'VACUUM FULL') + (select count(*) from pg_catalog.pg_stat_progress_vacuum) as vacuums
    from pg_catalog.pg_stat_progress_cluster
),
