with relations(path, "table", rows, total, hides_rows, fired_triggers, bounds) as (
    select format('%I.%I', nspname, relname), format('%I.%I', nspname, relname), held.rows, total, is_forced and not (rolsuper or rolbypassrls),
        array(
            select distinct json_object('name': quote_ident(tgname),
                'columns': array(select quote_ident(attname) from pg_attribute where attrelid = tgrelid and attnum = any(tgattr::int2[])) returning jsonb)
            from pg_trigger join pg_proc p on p.oid = tgfoid
            where tgrelid = any(leaves) and not tgisinternal and tgtype & 16 <> 0 and pronamespace is distinct from to_regnamespace($1::text)
                and tgenabled in ('A', case when has_parameter_privilege('session_replication_role', 'SET') then 'R' else 'O' end)),
        array(
            select distinct on (bound = 'DEFAULT') bound from pg_inherits join pg_class p on p.oid = inhrelid cross join pg_get_expr(relpartbound, p.oid) bound
            where inhparent = c.oid and p.relispartition)
    from pg_class c join pg_namespace n on n.oid = relnamespace join pg_roles on rolname = current_user
    cross join lateral (select array(select relid::oid from pg_partition_tree(c.oid) where isleaf union select c.oid where relkind <> 'p')) l(leaves)
    cross join lateral (
        select coalesce(sum(pg_table_size(oid)), 0)::bigint, coalesce(sum(pg_total_relation_size(oid)), 0)::bigint, coalesce(bool_or(relrowsecurity and relforcerowsecurity), false)
        from pg_class where oid = any(leaves)
    ) held(rows, total, is_forced)
    where relkind in ('r', 'p', 'm') and not starts_with(nspname, 'pg_') and nspname <> 'information_schema'
)
select json_object('major': current_setting('server_version_num')::int / 10000, 'is_standby': pg_is_in_recovery(),
    'records': (select coalesce(json_object_agg(concat('schema ', $1::text), json_object('owner': pg_get_userbyid(owner), 'admits': false)), '{}') from (
        select nspowner from pg_namespace where nspname = $1::text and not pg_has_role(nspowner, 'USAGE') and not has_schema_privilege(oid, 'CREATE')
        union all select datdba from pg_database where datname = current_database() and not $2 and to_regnamespace($1::text) is null and not has_database_privilege(oid, 'CREATE')) o(owner)),
    'relations': (select coalesce(json_object_agg(path, to_jsonb(relations) - 'path'), '{}') from relations))
