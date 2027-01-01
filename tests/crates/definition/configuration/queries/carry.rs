use crate::resources::queries::db;

// --- [MODULES] -------------------------------------------------------------------------

mod resources;

// --- [ENTRY_POINTS] --------------------------------------------------------------------

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let pool = sqlx::PgPool::connect(&std::env::var("DATABASE_URL")?).await?;
    let rows = db::import().fetch_all(&pool).await?;
    assert_eq!((rows[0].medium, &rows[0].sides), (Some(db::Medium::_7Inch), &Some(vec![Some(4), None])));
    for is_kept in [false, true] {
        let mut transaction = pool.begin().await?;
        for row in &rows {
            let written = db::write_sample(
                Some(row.id),
                Some(&row.title),
                row.flagged,
                row.tracks,
                row.plays,
                row.price,
                row.fee.as_ref(),
                row.loudness,
                row.cover.as_deref(),
                row.code,
                row.released,
                row.sold_at,
                row.length,
                row.details.as_ref(),
                row.tags.as_deref(),
                row.counts.as_deref(),
                row.medium,
                row.media.as_deref(),
                row.sides.as_deref(),
                Some(&row.catalog_note),
            );
            let written = written.fetch_one(&mut *transaction).await?;
            assert_eq!((&written.fee, &written.media, &written.tags), (&row.fee, &row.media, &row.tags));
        }
        if is_kept {
            transaction.commit().await?;
        } else {
            assert_eq!(db::clear().execute(&mut *transaction).await?.rows_affected(), 2);
            transaction.rollback().await?;
        }
    }
    let [given, span] = [sqlx::postgres::types::PgRange::from(1..=4), sqlx::postgres::types::PgRange::from(1..5)];
    let overlap = db::overlap(Some(&[Some(1), None]), None, Some(&[Some(3)]), Some(&7.into()), Some(&given)).fetch_one(&pool).await?;
    assert_eq!((overlap.grid, overlap.has_three, overlap.rounded, overlap.span), (Some(vec![Some(1), None]), Some(true), Some(7.into()), Some(span)));
    Ok(())
}
