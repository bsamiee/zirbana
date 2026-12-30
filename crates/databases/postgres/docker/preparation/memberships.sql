SELECT format('GRANT %I TO CURRENT_USER WITH INHERIT TRUE', rolname) FROM pg_roles
WHERE oid IN (SELECT refobjid FROM pg_shdepend WHERE refclassid = 'pg_authid'::regclass AND deptype = 'o' AND dbid = (SELECT oid FROM pg_database WHERE datname = current_database()))
    AND NOT pg_has_role(oid, 'USAGE') AND pg_has_role(oid, 'MEMBER WITH ADMIN OPTION')
\gexec
