//! The registry may only grow. The registry state comes from an indexer nobody checks, and the keys
//! mail is sealed to and signatures are checked against are read from it. The contract only ever inserts addresses,
//! so what one read showed about an address holds for ever: every whole read ([`Orchestrator::chain_view`]) is
//! compared here with everything this device has seen before (`store::pins`), and
//!
//! - an address seen before with another record (other keys, another kind, another nullifier or sealed name), or
//! - an address seen before that a read at the same height or later no longer has
//!
//! means the indexer is lying now or lied before. The read is refused ([`OrchError::RegistryChanged`]: nothing is
//! sealed to a key from it and no signature is checked against it), an alarm is written down for the user
//! (`key_alarms`) and the app is told ([`OrchEvent::KeyAlarm`]). Nothing clears it but a read that agrees again with
//! what was seen: there is no "trust the new keys" button, since that is what an attacker would want pressed.
//!
//! This pins every address on first sight (and so every correspondent on first use), which does not catch a lie told
//! the first time an address is seen: that needs a second source or a light client.

use std::collections::HashMap;

use sha2::{Digest, Sha256};

use super::chain::ChainView;
use super::ports::{Chain, Issuer, Relayer};
use super::{OrchError, OrchEvent, Orchestrator, Result};
use crate::protocol::{AddressEntry, AddressKind};
use crate::store::{KeyAlarmKind, RegistryPin, SlotKind};

/// Alarms written down from one read at most (our own addresses and correspondents first).
const MAX_ALARMS_PER_READ: usize = 20;

/// Everything pinned, in memory (loaded once from the store).
pub(crate) struct Pins {
    records: HashMap<[u8; 32], RegistryPin>,
    /// The highest block a pinned read was at.
    height: u32,
}

/// How a read that agrees with the pins stands against them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Growth {
    /// At the height of the latest pinned read or later, with everything seen before.
    Current,
    /// Below the height of a read already pinned: it may rightly miss addresses, so it is not one to take a key or a
    /// "not found" from.
    Behind,
}

fn hex32(text: &str) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    hex::decode_to_slice(text, &mut out).ok()?;
    Some(out)
}

/// The record of `entry` as it is pinned; `None` if it is malformed (the sidecar never produces that).
fn pin_of(entry: &AddressEntry) -> Option<RegistryPin> {
    let mut rest = Sha256::new();
    rest.update(hex32(&entry.slot_nul)?);
    rest.update(hex::decode(&entry.name_cipher).ok()?);
    Some(RegistryPin {
        addr_key: hex32(&entry.addr_key)?,
        kind: if entry.kind == AddressKind::Alias { SlotKind::Alias } else { SlotKind::Mailbox },
        enc_pk: hex32(&entry.enc_pk)?,
        auth_pk: hex32(&entry.auth_pk)?,
        rest: rest.finalize().into(),
        used: false,
    })
}

fn same_record(a: &RegistryPin, b: &RegistryPin) -> bool {
    a.kind == b.kind && a.enc_pk == b.enc_pk && a.auth_pk == b.auth_pk && a.rest == b.rest
}

impl<C: Chain, I: Issuer, R: Relayer> Orchestrator<C, I, R> {
    /// Checks a whole registry read against everything seen before and pins what is new in it (see the top of this
    /// file). `Err(RegistryChanged)`: the read contradicts a pin and must not be used.
    pub(crate) async fn check_growth(&self, view: &ChainView) -> Result<Growth> {
        let mut guard = self.pins.lock().await;
        if guard.is_none() {
            let (pins, height) = self.db(|s| s.registry_pins()).await?;
            *guard = Some(Pins { records: pins.into_iter().map(|p| (p.addr_key, p)).collect(), height });
        }
        let pins = guard.as_mut().ok_or(OrchError::Internal)?;

        let mut seen: HashMap<[u8; 32], RegistryPin> = HashMap::with_capacity(view.addresses.len());
        let mut contradicted: Vec<(KeyAlarmKind, [u8; 32])> = Vec::new();
        for entry in &view.addresses {
            let pin = pin_of(entry).ok_or(OrchError::MidnightUnavailable)?;
            // The same address twice in one read, with two records: the contract cannot hold that.
            if seen.insert(pin.addr_key, pin).is_some_and(|other| !same_record(&other, &pin)) {
                contradicted.push((KeyAlarmKind::Changed, pin.addr_key));
            }
        }
        let behind = view.block_height < pins.height;
        for (addr_key, pinned) in &pins.records {
            match seen.get(addr_key) {
                Some(now) if same_record(now, pinned) => {}
                Some(_) => contradicted.push((KeyAlarmKind::Changed, *addr_key)),
                None if behind => {}
                None => contradicted.push((KeyAlarmKind::Missing, *addr_key)),
            }
        }
        if !contradicted.is_empty() {
            log::error!(
                "registry: a read contradicts what was seen before ({} addresses changed or gone): not used",
                contradicted.len()
            );
            // Correspondents first: with more than fit, those are the ones to name.
            contradicted.sort_by_key(|(_, addr_key)| !pins.records.get(addr_key).is_some_and(|p| p.used));
            contradicted.truncate(MAX_ALARMS_PER_READ);
            let now = self.now();
            self.db(move |s| {
                for (kind, addr_key) in &contradicted {
                    s.raise_key_alarm(*kind, addr_key, now)?;
                }
                Ok(())
            })
            .await?;
            if let Some(tx) = &self.d.events {
                let _ = tx.send(OrchEvent::KeyAlarm);
            }
            return Err(OrchError::RegistryChanged);
        }

        let new: Vec<RegistryPin> = seen.values().filter(|p| !pins.records.contains_key(&p.addr_key)).copied().collect();
        if !new.is_empty() || view.block_height > pins.height {
            let (height, now, rows) = (view.block_height, self.now(), new.clone());
            self.db(move |s| s.pin_registry(&rows, height, now)).await?;
            pins.records.extend(new.into_iter().map(|p| (p.addr_key, p)));
            pins.height = pins.height.max(height);
        }
        Ok(if behind { Growth::Behind } else { Growth::Current })
    }

    /// This device uses `addr_key` as a correspondent, written `address` (a mail is sealed to its key, or a
    /// signature checked against it): noted on its pin, once, so an alarm about it can name the address.
    pub(crate) async fn note_correspondent(&self, addr_key: [u8; 32], address: &str) {
        {
            let mut guard = self.pins.lock().await;
            let Some(pin) = guard.as_mut().and_then(|pins| pins.records.get_mut(&addr_key)) else { return };
            if pin.used {
                return;
            }
            pin.used = true;
        }
        let address = address.to_owned();
        let _ = self.db(move |s| s.mark_pin_used(&addr_key, &address)).await;
    }
}
