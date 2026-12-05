//! `media_assets.search_text`: the filename, every language's alt text, title and caption, the
//! tag names and the credit, normalised by the SQL function `media_search_text` (lower case,
//! `unaccent`, no Arabic short vowels), which also normalises the searched words: "Dattes",
//! "dattes" and "datte" find the date palm photos, "تمر" finds "تَمْر". Rebuilt by the API after
//! every change of those texts, in the same transaction.

use sqlx::PgConnection;
use uuid::Uuid;

pub async fn refresh(conn: &mut PgConnection, id: Uuid) -> sqlx::Result<()> {
    sqlx::query!(
        "UPDATE media_assets m
         SET search_text = media_search_text(concat_ws(' ',
             m.original_filename,
             (SELECT string_agg(concat_ws(' ', t.alt_text, t.title, t.caption), ' ')
              FROM media_asset_translations t WHERE t.media_asset_id = m.id),
             (SELECT string_agg(tt.name, ' ')
              FROM media_tags mt JOIN tag_translations tt ON tt.tag_id = mt.tag_id
              WHERE mt.media_id = m.id),
             m.credit))
         WHERE m.id = $1",
        id
    )
    .execute(conn)
    .await?;
    Ok(())
}
