with omitted as (
    select pattern, name from jsonb_array_elements_text(:'omit') pattern left join (
        select nspname || '.' || relname, format('%I.%I', nspname, relname) from pg_class c join pg_namespace n on n.oid = relnamespace
        where relkind in ('r', 'p') and not starts_with(nspname, 'pg_') and nspname <> 'information_schema'
            and not exists (select from pg_depend where classid = 'pg_class'::regclass and objid = c.oid and deptype = 'e')
    ) tables(path, name) on path like replace(regexp_replace(pattern, '[\\%_]', '\\\&', 'g'), '*', '%')
)
select statement from (
    select 0, 'TRUNCATE ' || string_agg(distinct name, ', ') || ' RESTART IDENTITY' from omitted
    union all select distinct 1, format('SELECT %L', case when name is null then json_object('unmatched': pattern) else json_object('rows': name) end) from omitted
) statements(step, statement) order by step, statement
\gexec
select coalesce(bool_or(extname = 'pg_cron'), false) as has_cron, coalesce(bool_or(extname = 'pgmq'), false) as has_pgmq from pg_extension
\gset
\if :has_cron
update cron.job set active = false where active returning json_object('cron-job': coalesce(jobname, 'number ' || jobid));
truncate cron.job_run_details;
\endif
\if :has_pgmq
select format('TRUNCATE pgmq.%I, pgmq.%I RESTART IDENTITY; SELECT %L', pgmq.format_table_name(queue_name, 'q'), pgmq.format_table_name(queue_name, 'a'), json_object('queue': queue_name))
from pgmq.list_queues()
\gexec
\endif
select format('ALTER SUBSCRIPTION %1$I DISABLE; ALTER SUBSCRIPTION %1$I SET (slot_name = NONE); DROP SUBSCRIPTION %1$I; SELECT %2$L', subname, json_object('subscription': subname))
from pg_subscription join pg_database d on d.oid = subdbid where datname = current_database()
\gexec
select distinct json_object('foreign-server': srvname)::text from pg_user_mappings;
select format('DROP USER MAPPING FOR %s SERVER %I', case umuser when 0 then 'PUBLIC' else quote_ident(usename) end, srvname) from pg_user_mappings
\gexec
select json_object('large-objects': count(*)) from pg_largeobject_metadata having count(*) > 0;
