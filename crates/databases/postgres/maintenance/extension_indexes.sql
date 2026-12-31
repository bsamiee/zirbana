with recursive database(mark) as (
    select coalesce(comment, '{}')::jsonb from pg_database cross join lateral shobj_description(oid, 'pg_database') comment
    where datname = current_database() and (comment is null or comment is json object)
), uses(extension, classid, objid) as (
    select refobjid, classid, objid from pg_depend where refclassid = 'pg_extension'::regclass and deptype = 'e'
    union
    select u.extension, d.classid, d.objid from uses u join pg_depend d on (d.refclassid, d.refobjid) = (u.classid, u.objid)
    where u.classid <> 'pg_class'::regclass and d.deptype <> 'e'
), indexed(index, extension) as (
    select objid, extension from uses where classid = 'pg_class'::regclass
    union select a.attrelid, u.extension from uses u join pg_attribute a on a.atttypid = u.objid where u.classid = 'pg_type'::regclass
), dependent(index, file, bytes, extension, name, is_outdated) as (
    select c.oid, c.relfilenode::bigint, c.relpages * current_setting('block_size')::bigint, x.oid, x.extname::text,
           coalesce(built ->> 'version' <> x.extversion or built -> 'outdated_files' @> to_jsonb(c.relfilenode::bigint), false)
    from indexed join pg_class c on c.oid = index and c.relkind = 'i' and c.relpersistence <> 't' join pg_extension x on x.oid = extension
    left join lateral (select mark #> array['extensions', x.oid::text] from database where coalesce(mark ->> 'owner', $1) = $1) recorded(built) on true
)
