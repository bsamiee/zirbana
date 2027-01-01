with recursive database(mark) as (
    select coalesce(comment, '{}')::jsonb from pg_database cross join lateral shobj_description(oid, 'pg_database') comment
    where datname = current_database() and case when comment is null or comment is json object then coalesce(comment::jsonb ->> 'owner', $1) = $1 end
), uses(extension, classid, objid) as (
    select refobjid, classid, objid from pg_depend where refclassid = 'pg_extension'::regclass and deptype = 'e'
    union
    select u.extension, d.classid, d.objid from uses u join pg_depend d on (d.refclassid, d.refobjid) = (u.classid, u.objid)
    where u.classid <> 'pg_class'::regclass and d.deptype <> 'e'
), indexed(oid, extension) as (
    select objid, extension from uses where classid = 'pg_class'::regclass union select attrelid, extension from uses join pg_attribute on atttypid = objid where classid = 'pg_type'::regclass
), dependent(index, file, bytes, extension, name, is_outdated) as (
    select c.oid::regclass, relfilenode::bigint, relpages * current_setting('block_size')::bigint, extension, extname,
           coalesce(built ->> 'version' <> extversion or built -> 'outdated_files' @> to_jsonb(relfilenode::bigint), false)
    from indexed join pg_class c using (oid) join pg_extension x on x.oid = extension left join database on true
    cross join lateral (select mark #> array['extensions', extension::text]) recorded(built) where relkind = 'i' and relpersistence <> 't'
)
select json_object(
    'outdated': array(select json_object('name': index, 'extensions': json_arrayagg(name order by name), 'bytes': bytes)
                      from dependent group by index, bytes having bool_or(is_outdated or name = any($2)) order by bytes desc, index::text),
    'recording': (select format('COMMENT ON DATABASE %I IS %L', current_database(), mark || jsonb_build_object('extensions', builds)) from database cross join (
                      select jsonb_object_agg(oid, jsonb_build_object('version', extversion, 'outdated_files', array(select file from dependent where extension = oid and is_outdated order by file)))
                      from pg_extension) recorded(builds) where mark -> 'extensions' is distinct from builds))
