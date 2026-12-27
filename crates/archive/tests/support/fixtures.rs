#![allow(dead_code)]
//! Shared test-store, SQL count, vector insertion, and solid-PNG helpers for archive integration tests.
//! Lives beside `support/throttle.rs` using the same `mod support { pub mod ...; }` pattern.
use anyhow::Result;
use heimdall_archive::{audio, store};
use rusqlite::{params, Connection};

pub fn open_store() -> Result<(tempfile::TempDir, Connection)> {
    let dir = tempfile::tempdir()?;
    let db = store::open(dir.path())?;
    Ok((dir, db))
}

pub fn count_ok(db: &Connection, sql: &str) -> Result<i64> {
    Ok(db.query_row(sql, [], |r| r.get(0))?)
}

pub fn count(db: &Connection, sql: &str) -> i64 {
    count_ok(db, sql).unwrap()
}

pub fn put_vector(db: &Connection, values: &[f32], level: i32) -> Result<String> {
    let bytes = audio::pcm_bytes(values);
    let id = heimdall_archive::hash(&bytes);
    db.execute(
        "INSERT OR IGNORE INTO vectors VALUES(?1,?2,?3)",
        params![id, values.len() as i64, zstd::bulk::compress(&bytes, level)?],
    )?;
    Ok(id)
}

pub fn solid_png(side: u32, value: u8) -> Result<Vec<u8>> {
    let mut bytes = std::io::Cursor::new(vec![]);
    image::DynamicImage::ImageRgb8(
        image::RgbImage::from_raw(side, side, vec![value; (side * side * 3) as usize]).unwrap(),
    )
    .write_to(&mut bytes, image::ImageFormat::Png)?;
    Ok(bytes.into_inner())
}
