, acls(id, command, kind, columns, wish, owner, successor, acl) as materialized (
    select row_number() over (), * from (select distinct command, kind, columns, wish, owner, successor, acl from granted) held
), entries(id, successor, grantor, grantee, privilege, is_grantable) as (
    select id, successor, case grantor when owner then successor else grantor end, case grantee when owner then successor else grantee end, privilege_type, is_grantable from acls cross join aclexplode(acl)
), options(id, role, privilege, depth) as (
    select id, grantee, privilege, 1 from entries where is_grantable and grantor = successor and grantee <> successor
    union all select e.id, e.grantee, e.privilege, depth + 1 from options o join entries e on e.id = o.id and e.grantor = o.role and e.privilege = o.privilege where e.is_grantable and e.grantee <> e.successor
), drift(id, step, action, party) as (
    select id, -depth, format('REVOKE %s%s', case when is_kept then 'GRANT OPTION FOR ' end, string_agg(privilege || columns, ', ' order by privilege)),
           format('FROM %s%s CASCADE', name, case when command = '' then format(' GRANTED BY %I', pg_get_userbyid(grantor)) end)
    from wishes join entries e using (id) join acls using (id, successor)
    cross join lateral (select privilege = any(privileges), coalesce((select max(depth) from options o where o.id = e.id and o.role = e.grantor and o.privilege = e.privilege), 0)) found(is_kept, depth)
    where grantee = role and role <> successor and is_exact and (is_grantable or not is_kept) group by id, depth, is_kept, name, command, grantor
    union all
    select id, 1, format('GRANT %s', string_agg(wished, ', ' order by wished)), format('TO %s', name) from wishes w cross join unnest(privileges) wished
    where not exists (select from entries e where e.id = w.id and e.grantee = w.role and e.privilege = wished) group by id, name
), stale as materialized (
    select * from drift join acls using (id)
), changes(rank, classid, holder, step, statement) as (
    select case classid when 'pg_database'::regclass then 0 when 0 then 1 when 'pg_namespace'::regclass then 2 else 3 end, classid, holder, step,
           concat(command, action, ' ON ', kind, case when classid <> 0 then ' ' || (pg_identify_object(classid, oid, 0)).identity end, ' ', party)
    from stale join granted using (command, kind, columns, wish, owner, successor, acl)
    union all select * from others
)
select string_agg(statement, '; ' order by step nulls first, statement) from changes group by rank, classid, holder order by rank, classid, holder
