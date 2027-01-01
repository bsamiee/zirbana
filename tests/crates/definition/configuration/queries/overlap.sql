select
    $1::bigint [] as grid,
    $2::timestamptz as at,
    $3 && array[3] as has_three,
    round($4::numeric) as rounded,
    $5::int8range as span
