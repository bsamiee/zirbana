set search_path = '';
set timezone = 'UTC';
set datestyle = 'ISO, YMD';
set intervalstyle = 'postgres';
set extra_float_digits = 3;
set bytea_output = 'hex';
set lc_monetary = 'C';
begin isolation level repeatable read read only;
:snapshot;
select format('COMMIT AND CHAIN; %s; SELECT jsonb_agg(jsonb_build_array(name, rows, contents, is_supplied)) FROM (%s) counted(name, rows, contents, is_supplied)', :'snapshot',
    string_agg(format('SELECT %L, count(*), coalesce(sum(hashtextextended(row_to_json(t.*)::text, 0)), 0), %L::boolean FROM (SELECT %s FROM ONLY %s) t',
        root::regclass, is_supplied, columns, oid::regclass), ' UNION ALL '))
from (
    select c.oid, root, row_number() over (order by c.oid) - 1 as position,
        (select string_agg(quote_ident(attname), ', ' order by attname) from pg_attribute where attrelid = c.oid and attnum > 0 and not attisdropped and attgenerated = '') as columns,
        exists (select from pg_depend where classid = 'pg_class'::regclass and objid = root and refclassid = 'pg_extension'::regclass and deptype = 'e')
            and not exists (select from pg_extension cross join unnest(extconfig, extcondition) configured(oid, condition) where configured.oid = root and condition = '') as is_supplied
    from pg_class c join pg_namespace n on n.oid = relnamespace cross join coalesce(pg_partition_root(c.oid), c.oid) root
    where relkind = 'r' and not starts_with(nspname, 'pg_') and nspname <> 'information_schema'
        and has_schema_privilege(n.oid, 'USAGE') and has_table_privilege(c.oid, 'SELECT') and not row_security_active(c.oid)
) relations where position % :sessions = :session group by position / (:sessions * 100)
\gexec
