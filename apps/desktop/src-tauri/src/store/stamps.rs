//! The send numbers of each bono and day already handed to the server with a send stamp (`send_stamps`).
//! A stamp's nullifier is spent once the server sees it, so a number is written here before its delivery goes out,
//! and none below `next` is ever proved again.

use rusqlite::{OptionalExtension, params};

use super::{LocalStore, Result};

impl LocalStore {
    /// The first send number of bono leaf `(n, k)` on `day` that was never handed to the server (0 if none was).
    pub fn stamp_next(&self, n: u32, k: u32, day: u32) -> Result<u32> {
        let sql = "SELECT next FROM send_stamps WHERE n = ?1 AND k = ?2 AND day = ?3";
        Ok(self.conn().query_row(sql, params![n, k, day], |row| row.get(0)).optional()?.unwrap_or(0))
    }

    /// Send number `index` of bono leaf `(n, k)` on `day` goes to the server now: `next` passes it (it never goes
    /// down). Rows of days before yesterday are dropped.
    pub fn stamp_spent(&self, n: u32, k: u32, day: u32, index: u32) -> Result<()> {
        let next = index.checked_add(1).ok_or(super::StoreError::OutOfRange)?;
        self.write(|tx| {
            tx.execute(
                "INSERT INTO send_stamps (n, k, day, next) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(n, k, day) DO UPDATE SET next = max(next, excluded.next)",
                params![n, k, day, next],
            )?;
            tx.execute("DELETE FROM send_stamps WHERE day < ?1", [day.saturating_sub(1)])?;
            Ok(())
        })
    }
}
