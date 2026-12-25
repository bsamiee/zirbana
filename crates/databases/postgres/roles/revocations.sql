revocations(classid, oid, role, statement) as (
    select distinct classid, objid, grantee,
           format('REVOKE ALL ON %s %s FROM %I GRANTED BY %I CASCADE', case when type in ('function', 'procedure', 'aggregate') then 'ROUTINE' when type in ('view', 'materialized view', 'foreign table') then 'TABLE'
                                                                            when type = 'server' then 'FOREIGN SERVER' when type = 'foreign-data wrapper' then 'FOREIGN DATA WRAPPER' else upper(type) end,
                  identity, pg_get_userbyid(grantee), pg_get_userbyid(grantor))
    from pg_shdepend join pg_database held on datname = current_database() and (dbid = held.oid or classid = 'pg_database'::regclass and objid = held.oid)
    cross join pg_identify_object(classid, objid, 0) cross join aclexplode(pg_get_acl(classid, objid, objsubid))
    where refclassid = 'pg_authid'::regclass and refobjid = grantee and deptype = 'a' and classid <> 'pg_default_acl'::regclass and pg_has_role(grantor, 'USAGE')
)
