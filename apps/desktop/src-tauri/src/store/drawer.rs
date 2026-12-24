//! The tranches of the server's drawer this installation has gone through (migration v23, `mail::drawer`).

use std::collections::HashMap;

use rusqlite::params;

use super::{Bytes32, LocalStore, Result};

impl LocalStore {
    /// The tranches of `addr_key` already gone through, by id: `true` if everything they hold is stored here (they may
    /// be confirmed), `false` if something in them could not be read.
    pub fn drawer_tranches(&self, addr_key: &Bytes32) -> Result<HashMap<String, bool>> {
        let sql = "SELECT tranche, whole FROM drawer_tranches WHERE addr_key = ?1";
        Ok(self.query_all(sql, [addr_key], |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect())
    }

    /// These tranches have been gone through.
    pub fn keep_drawer_tranches(&self, addr_key: &Bytes32, tranches: &[(String, bool)]) -> Result<()> {
        self.write(|tx| {
            for (tranche, whole) in tranches {
                tx.execute(
                    "INSERT INTO drawer_tranches (addr_key, tranche, whole) VALUES (?1, ?2, ?3)
                     ON CONFLICT(addr_key, tranche) DO UPDATE SET whole = excluded.whole",
                    params![addr_key, tranche, whole],
                )?;
            }
            Ok(())
        })
    }

    /// The server no longer has these tranches.
    pub fn forget_drawer_tranches(&self, addr_key: &Bytes32, tranches: &[String]) -> Result<()> {
        self.write(|tx| {
            for tranche in tranches {
                tx.execute("DELETE FROM drawer_tranches WHERE addr_key = ?1 AND tranche = ?2", params![addr_key, tranche])?;
            }
            Ok(())
        })
    }

    /// Every tranche is to be gone through again (what it holds is already here, and is not stored twice).
    #[cfg(test)]
    pub fn forget_all_drawer_tranches(&self) -> Result<()> {
        self.exec("DELETE FROM drawer_tranches", [])
    }

    /// The tranches that could not be read whole are to be tried again.
    pub fn retry_drawer_tranches(&self, addr_key: &Bytes32) -> Result<()> {
        self.exec("DELETE FROM drawer_tranches WHERE addr_key = ?1 AND whole = 0", [addr_key])
    }
}
