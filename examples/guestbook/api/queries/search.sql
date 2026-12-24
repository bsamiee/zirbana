SELECT id, message
FROM entries
WHERE message ILIKE '%' || $1::text || '%'
ORDER BY CASE WHEN $1 <> '' THEN similarity(message, $1) END DESC, id DESC
LIMIT 50
