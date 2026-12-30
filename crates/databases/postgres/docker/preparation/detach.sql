SELECT coalesce(bool_or(extname = 'pg_cron'), false) AS has_cron, coalesce(bool_or(extname = 'pgmq'), false) AS has_pgmq FROM pg_extension
\gset
\if :has_cron
UPDATE cron.job SET active = false WHERE active RETURNING jsonb_build_object('cron-job', coalesce(jobname, 'number ' || jobid));
TRUNCATE cron.job_run_details;
\endif
\if :has_pgmq
SELECT unnest(ARRAY[
    format('TRUNCATE pgmq.%I, pgmq.%I RESTART IDENTITY', pgmq.format_table_name(queue_name, 'q'), pgmq.format_table_name(queue_name, 'a')),
    format('SELECT jsonb_build_object(''queue'', %L)', queue_name)
])
FROM pgmq.list_queues()
\gexec
\endif
SELECT unnest(ARRAY[
    format('ALTER SUBSCRIPTION %I DISABLE', subname),
    format('ALTER SUBSCRIPTION %I SET (slot_name = NONE)', subname),
    format('DROP SUBSCRIPTION %I', subname),
    format('SELECT jsonb_build_object(''subscription'', %L)', subname)
])
FROM pg_subscription WHERE subdbid = (SELECT oid FROM pg_database WHERE datname = current_database())
\gexec
SELECT DISTINCT jsonb_build_object('foreign-server', srvname) FROM pg_user_mappings;
SELECT format('DROP USER MAPPING FOR %s SERVER %I', CASE umuser WHEN 0 THEN 'PUBLIC' ELSE quote_ident(usename) END, srvname) FROM pg_user_mappings
\gexec
SELECT jsonb_build_object('large-objects', count(*)) FROM pg_largeobject_metadata HAVING count(*) > 0;
