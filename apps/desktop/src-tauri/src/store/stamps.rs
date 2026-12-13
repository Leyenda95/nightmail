//! The send numbers of each bono and day already handed to the server with a send stamp (`stamp_numbers`). A stamp's
//! nullifier is spent once the server sees it, so a number is written here before its delivery goes out, and none
//! below `next` is ever proved again (the numbers of stamps made and then thrown away unsent are kept in memory,
//! `crate::stamp`). Per bono `n`, not per leaf: the nullifier comes from the bono's secret, so its leaves share the
//! count.

use rusqlite::{OptionalExtension, params};

use super::{LocalStore, Result};

impl LocalStore {
    /// The first send number of bono `n` on `day` above every one handed to the server (0 if none was).
    pub fn stamp_next(&self, n: u32, day: u32) -> Result<u32> {
        let sql = "SELECT next FROM stamp_numbers WHERE n = ?1 AND day = ?2";
        Ok(self.conn().query_row(sql, params![n, day], |row| row.get(0)).optional()?.unwrap_or(0))
    }

    /// Send number `index` of bono `n` on `day` goes to the server now: `next` passes it (it never goes down). Rows of
    /// days before yesterday are dropped.
    pub fn stamp_spent(&self, n: u32, day: u32, index: u32) -> Result<()> {
        let next = index.checked_add(1).ok_or(super::StoreError::OutOfRange)?;
        self.write(|tx| {
            tx.execute(
                "INSERT INTO stamp_numbers (n, day, next) VALUES (?1, ?2, ?3)
                 ON CONFLICT(n, day) DO UPDATE SET next = max(next, excluded.next)",
                params![n, day, next],
            )?;
            tx.execute("DELETE FROM stamp_numbers WHERE day < ?1", [day.saturating_sub(1)])?;
            Ok(())
        })
    }
}
