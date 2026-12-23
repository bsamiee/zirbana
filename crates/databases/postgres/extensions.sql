with recursive held(name, version) as (
    select key, value from jsonb_each_text($2)
), requested(name, version) as (
    select key collate "C", coalesce(value, default_version) from jsonb_each_text($1) left join pg_available_extensions a on a.name = key
), steps(name, version, previous, depth) as (
    select r.name, r.version, h.version, 0 from requested r left join held h using (name) where h.name is null or r.version is distinct from h.version
    union all
    select q.name::text, coalesce(r.version, a.default_version), h.version, s.depth + 1
    from steps s
    cross join lateral (
        select distinct unnest(v.requires) from pg_available_extension_versions v
        where v.name = s.name and v.version = any(coalesce(
            (select (string_to_array(path, '--'))[2:] from pg_extension_update_paths(s.name) where source = s.previous and target = s.version), array[s.version]))
    ) q(name)
    left join pg_available_extensions a on a.name = q.name left join requested r on r.name = q.name left join held h on h.name = q.name
    where h.name is null or r.version <> h.version
) cycle name set is_cycle using visited
select name, previous as installed, coalesce(version, '') as version, name not in (select name from requested) as dependency,
       case when version is null then 'is unavailable or has no default version on this server'
            when previous is null and not exists (select from pg_available_extension_versions v where v.name = s.name and v.version = s.version)
                then format('has no installation path for version %s on this server', version)
            when previous is not null and not exists (select from pg_extension_update_paths(s.name) where source = previous and target = s.version and path is not null)
                then format('has no update path from %s to %s on this server', previous, version) end as refusal
from steps s where not is_cycle group by name, previous, version order by max(depth) desc, name
