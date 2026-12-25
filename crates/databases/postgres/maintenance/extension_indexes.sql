with recursive uses(extension, classid, objid) as (
    select refobjid, classid, objid from pg_depend where refclassid = 'pg_extension'::regclass and deptype = 'e'
    union
    select u.extension, d.classid, d.objid from uses u join pg_depend d on (d.refclassid, d.refobjid) = (u.classid, u.objid)
    where u.classid <> 'pg_class'::regclass and d.deptype <> 'e'
), indexed(index, extension) as (
    select objid, extension from uses where classid = 'pg_class'::regclass
    union select a.attrelid, u.extension from uses u join pg_attribute a on a.atttypid = u.objid where u.classid = 'pg_type'::regclass
)
select c.oid::regclass::text as name, array_agg(x.extname::text order by x.extname) as extensions, c.relpages * current_setting('block_size')::bigint as bytes,
       bool_or(age(c.xmin) > age(x.xmin)) as is_outdated
from indexed join pg_class c on c.oid = index and c.relkind = 'i' and c.relpersistence <> 't' join pg_extension x on x.oid = extension
group by c.oid, c.relpages order by is_outdated desc, bytes desc, name
