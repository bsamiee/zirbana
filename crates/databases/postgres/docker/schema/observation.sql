with objects(classid, oid, kind, namespace, owner, admits) as (
    select 'pg_namespace'::regclass::oid, oid, 'schema', nspname, nspowner, has_schema_privilege(oid, 'CREATE') from pg_namespace
    union all select 'pg_class'::regclass, c.oid, case relkind when 'v' then 'view' when 'm' then 'materialized-view' when 'S' then 'sequence' when 'c' then 'type' else 'table' end, nspname, relowner, false
        from pg_class c join pg_namespace n on n.oid = relnamespace where relkind in ('r', 'p', 'v', 'm', 'S', 'c')
    union all select 'pg_proc'::regclass, p.oid, case prokind when 'a' then 'aggregate' else 'routine' end, nspname, proowner, false from pg_proc p join pg_namespace n on n.oid = pronamespace
    union all select 'pg_type'::regclass, t.oid, case typtype when 'd' then 'domain' else 'type' end, nspname, typowner, false from pg_type t join pg_namespace n on n.oid = typnamespace where typtype in ('d', 'e', 'r')
), foreign_objects(id, owner, admits) as (
    select concat_ws(' ', kind, i.identity), pg_get_userbyid(owner), admits from objects o cross join lateral pg_identify_object(classid, oid, 0) i
    where not pg_has_role(owner, 'USAGE') and not starts_with(namespace, 'pg_') and namespace <> 'information_schema'
        and not exists (select from pg_depend d where d.classid = o.classid and d.objid = o.oid and d.deptype = 'e')
    union all select concat_ws(' ', 'schema', $1::text), pg_get_userbyid(datdba), false from pg_database
    where datname = current_database() and to_regnamespace($1::text) is null and not has_database_privilege(oid, 'CREATE')
), login(sees_all_rows, silences_triggers) as (
    select rolsuper or rolbypassrls, has_parameter_privilege('session_replication_role', 'SET') from pg_roles where rolname = current_user
), relations(path, "table", rows, total, hides_rows, fired_triggers, bounds) as (
    select format('%I.%I', nspname, relname), jsonb_build_object('schema', nspname, 'name', relname), held.rows, held.total, held.is_forced and not sees_all_rows,
           (select coalesce(jsonb_agg(distinct jsonb_build_object('name', quote_ident(tgname), 'columns', array(select quote_ident(attname) from pg_attribute where attrelid = tgrelid and attnum = any(tgattr::int2[])))), '[]')
            from pg_trigger join pg_proc p on p.oid = tgfoid
            where tgrelid = any(parts.oids) and not tgisinternal and tgtype & 16 <> 0 and pronamespace is distinct from to_regnamespace($1::text)
              and tgenabled = any(case when silences_triggers then array['A', 'R']::"char"[] else array['O', 'A']::"char"[] end)),
           (select coalesce(jsonb_agg(distinct bound), '[]') from (
                select distinct on (pg_get_expr(p.relpartbound, p.oid) = 'DEFAULT') pg_get_expr(p.relpartbound, p.oid) from pg_inherits join pg_class p on p.oid = inhrelid where inhparent = c.oid and p.relispartition
            ) partitions(bound))
    from pg_class c join pg_namespace n on n.oid = relnamespace cross join login
    cross join lateral (select array(select relid::oid from pg_partition_tree(c.oid) where isleaf union select c.oid where relkind <> 'p')) parts(oids)
    cross join lateral (
        select coalesce(sum(pg_table_size(oid)), 0)::bigint as rows, coalesce(sum(pg_total_relation_size(oid)), 0)::bigint as total, coalesce(bool_or(relrowsecurity and relforcerowsecurity), false) as is_forced
        from pg_class where oid = any(parts.oids)
    ) held
    where relkind in ('r', 'p', 'm') and not starts_with(nspname, 'pg_') and nspname <> 'information_schema'
)
select jsonb_build_object('major', current_setting('server_version_num')::int / 10000, 'is_standby', pg_is_in_recovery(),
    'foreign_objects', (select coalesce(jsonb_object_agg(id, jsonb_build_object('owner', owner, 'admits', admits)), '{}') from foreign_objects),
    'relations', (select coalesce(jsonb_object_agg(path, to_jsonb(relations) - 'path'), '{}') from relations))
