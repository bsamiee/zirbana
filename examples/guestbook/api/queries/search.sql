select id, message
from entries
where message ilike '%' || $1::text || '%'
order by similarity(message, $1) desc, id desc
limit 50
