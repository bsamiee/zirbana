CREATE TEMPORARY TABLE omitted AS
SELECT pattern, name
FROM jsonb_array_elements_text(:'omit') pattern
LEFT JOIN (
    SELECT n.nspname || '.' || c.relname AS path, format('%I.%I', n.nspname, c.relname) AS name
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE c.relkind IN ('r', 'p') AND NOT starts_with(n.nspname, 'pg_') AND n.nspname <> 'information_schema'
        AND NOT EXISTS (SELECT FROM pg_depend WHERE classid = 'pg_class'::regclass AND objid = c.oid AND deptype = 'e')
) tables ON path LIKE replace(replace(replace(replace(pattern, '\', '\\'), '%', '\%'), '_', '\_'), '*', '%');
SELECT 'TRUNCATE ' || string_agg(DISTINCT name, ', ') || ' RESTART IDENTITY' FROM omitted WHERE name IS NOT NULL HAVING count(*) > 0
\gexec
SELECT DISTINCT CASE WHEN name IS NULL THEN jsonb_build_object('unmatched', pattern) ELSE jsonb_build_object('rows', name) END FROM omitted ORDER BY 1;
