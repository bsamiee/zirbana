with recursive available(name, version) as materialized (
    select name::text collate "C", default_version from pg_available_extensions
), installable(name, version, requires) as materialized (
    select name::text, version, requires::text[] from pg_available_extension_versions
), requested(database, name, version) as materialized (
    select d.key, e.key collate "C", coalesce(e.value, a.version, '')
    from jsonb_each($1) d cross join jsonb_each_text(d.value) e left join available a on a.name = e.key
), held(database, name, version) as materialized (
    select d.key, e.key collate "C", e.value
    from jsonb_object_keys($1) d(key)
    cross join jsonb_each_text(coalesce($2::jsonb -> d.key, (
        select jsonb_object_agg(extname, extversion) from pg_extension where $2 is null or current_database() = 'template1'
    ))) e
), outdated(database, name, version) as materialized (
    select database, name, h.version from held h full join requested r using (database, name) left join available a using (name)
    where h.version is distinct from coalesce(r.version, a.version, h.version)
), updates(name, source, target, versions) as materialized (
    select name, u.source, u.target, (string_to_array(u.path, '--'))[2:]
    from (select distinct name from outdated join available using (name) where outdated.version is not null) n
    cross join pg_extension_update_paths(name) u where u.path is not null
), steps(database, name, installed, version, depth) as (
    select r.database, r.name, h.version, r.version, 0
    from requested r left join held h using (database, name) where r.database in (select database from outdated)
    union all
    select s.database, q.name, h.version,
           coalesce(r.version, case when h.version is null or (q.name, h.version, a.version) in (select name, source, target from updates) then a.version end, h.version, ''),
           s.depth + 1
    from steps s
    left join updates u on (u.name, u.source, u.target) = (s.name, s.installed, s.version)
    cross join lateral (select distinct unnest(i.requires) from installable i where i.name = s.name and i.version = any(coalesce(u.versions, array[s.version]))) q(name)
    left join available a on a.name = q.name
    left join requested r on (r.database, r.name) = (s.database, q.name)
    left join held h on (h.database, h.name) = (s.database, q.name)
) cycle database, name set is_cycle using visited
select database, name, installed, version, min(depth) > 0 as dependency,
       'extension ' || name || ' ' || case when version = '' then 'is unavailable or has no default version on this server'
            when installed is null and (name, version) not in (select name, version from installable)
                then format('has no installation path for version %s on this server', version)
            when installed is not null and (name, installed, version) not in (select name, source, target from updates)
                then format('has no update path from %s to %s on this server', installed, version) end as refusal
from steps where not is_cycle and installed is distinct from version
group by database, name, installed, version order by database, max(depth) desc, name
