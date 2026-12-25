with recursive uses(index, classid, objid) as (
    (select c.oid, d.refclassid, d.refobjid from pg_class c join pg_depend d on (d.classid, d.objid) = ('pg_class'::regclass, c.oid)
     where c.relkind = 'i' and c.relpersistence <> 't' and d.refclassid not in ('pg_class'::regclass, 'pg_constraint'::regclass)
     union all
     select c.oid, 'pg_type'::regclass, t.oid from pg_type t join pg_attribute a on a.atttypid = t.oid join pg_class c on c.oid = a.attrelid
     where c.relkind = 'i' and c.relpersistence <> 't' and t.typnamespace <> 'pg_catalog'::regnamespace)
    union
    select u.index, d.refclassid, d.refobjid from uses u join pg_depend d using (classid, objid)
    where d.deptype <> 'e' and d.refclassid not in ('pg_class'::regclass, 'pg_namespace'::regclass)
)
select c.oid::regclass::text as name, array_agg(distinct x.extname::text) as extensions, c.relpages * current_setting('block_size')::bigint as bytes,
       bool_or(age(c.xmin) > age(x.xmin)) as is_outdated
from uses u join pg_depend d using (classid, objid) join pg_extension x on x.oid = d.refobjid join pg_class c on c.oid = u.index
where d.refclassid = 'pg_extension'::regclass and d.deptype = 'e' group by c.oid, c.relpages order by is_outdated desc, bytes desc, name
