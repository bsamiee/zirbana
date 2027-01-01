select format('GRANT %I TO CURRENT_USER WITH INHERIT TRUE', rolname) from pg_roles r where not pg_has_role(oid, 'USAGE') and pg_has_role(oid, 'MEMBER WITH ADMIN OPTION') and exists (
    select from pg_shdepend join pg_database d on d.oid = dbid where refclassid = 'pg_authid'::regclass and refobjid = r.oid and deptype = 'o' and datname = current_database())
\gexec
