with recursive installable(name, version, requires) as materialized (
    select name::text, version, requires::text[] from pg_available_extension_versions
), candidates(name, installed, version, is_requested, is_available) as materialized (
    select name, installed, coalesce(r.version, default_version), r.name is not null, a.name is not null
    from jsonb_each_text(coalesce($2::jsonb, (select jsonb_object_agg(extname, extversion) from pg_extension))) i(name, installed)
    full join jsonb_each_text($1) r(name, version) using (name)
    full join (select name::text, default_version from pg_available_extensions) a using (name)
), updates(name, source, target, versions) as materialized (
    select c.name, source, target, (string_to_array(path, '--'))[2:]
    from candidates c cross join pg_extension_update_paths(c.name) where installed <> version and is_available and path is not null
), targets(name, installed, version, is_requested, requires) as materialized (
    select name, installed, t.version, is_requested, array(
        select distinct unnest(requires) from installable l
        where l.name = c.name and l.version = any(coalesce((select versions from updates u where (u.name, source, target) = (c.name, installed, t.version)), array[t.version])))
    from candidates c cross join lateral (
        select case when is_requested or installed is null or (name, installed, version) in (select name, source, target from updates) then version else installed end
    ) t(version)
), steps(name, depth) as (
    select name, 0 from targets where is_requested
    union all select required, depth + 1 from steps join targets using (name) cross join unnest(requires) required
) cycle name set is_cycle using path
select name collate "C" as name, installed, coalesce(version, '') as version, min(depth) > 0 as is_dependency,
    format('extension %s ', name) || case when version is null then 'is unavailable or has no default version on this server'
        when installed is null and (name, version) not in (select name, version from installable) then format('has no installation path for version %s on this server', version)
        when installed is not null and (name, installed, version) not in (select name, source, target from updates)
            then format('has no update path from %s to %s on this server', installed, version) end as refusal
from steps left join targets using (name) where not is_cycle and installed is distinct from coalesce(version, '')
group by name, installed, version order by max(depth) desc, name collate "C"
