with recursive dependents(oid, depth) as (
    select oid, 0 from pg_class where relkind = 'm'
    union select ev_class, depth + 1 from dependents d join pg_depend on refclassid = 'pg_class'::regclass and refobjid = d.oid and classid = 'pg_rewrite'::regclass
    join pg_rewrite r on r.oid = objid and rulename = '_RETURN' and ev_class <> refobjid
)
select format('REFRESH MATERIALIZED VIEW %s', oid::regclass) from dependents join pg_class using (oid) where relkind = 'm' and relispopulated group by oid order by max(depth), oid
\gexec
select pg_clear_attribute_stats(schemaname, tablename, attname, inherited) from pg_stats cross join to_regclass(format('%I.%I', schemaname, tablename)) relation
where schemaname not in ('pg_catalog', 'information_schema')
    and (has_table_privilege(relation, 'MAINTAIN') or not exists (select from pg_depend where classid = 'pg_class'::regclass and objid = relation and deptype = 'e'));
select format('SELECT pg_clear_extended_stats(%L, %L, %L, %L, %L)', schemaname, tablename, statistics_schemaname, statistics_name, inherited) from pg_stats_ext
where current_setting('server_version_num')::int >= 190000
\gexec
analyze;
