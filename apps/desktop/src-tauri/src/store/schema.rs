//! Migrations keyed on `PRAGMA user_version`. To add one, append `MIGRATION_Vn` to `MIGRATIONS`; published
//! migrations are never edited.
//!
//! Cascade warning: the connection runs with `foreign_keys=ON`. If a future migration rebuilds a parent table
//! (`DROP TABLE` + `RENAME`), the `DROP` cascades into the children (`messages`, `sync_cursors`). To rebuild a
//! parent table, disable `foreign_keys` before `BEGIN` (it cannot be changed inside a transaction).
//!
//! Units: every instant is Unix seconds UTC (`i64`).

use rusqlite::{Connection, ErrorCode};

use super::{Result, StoreError};

// `open` creates `meta` before migrating (to bind the scope) and v1 declares it the same way with `IF NOT EXISTS`.
macro_rules! meta_ddl {
    () => {
        "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value BLOB NOT NULL) STRICT;"
    };
}

pub(super) const META_DDL: &str = meta_ddl!();

/// Schema notes:
/// - `bonos` has PK `(n, k)`: a bono can have two leaves (free k=0 and paid k=1) with the same `n`.
/// - One file per (network, contract), so `chain_cursor` (single row) and `journal` carry neither.
/// - STRICT tables (SQLite ≥ 3.37) and CHECK constraints tying slot state to slot data.
/// - `slots` keeps `pending_name` (mailbox name between reservation and reveal) and two attempt counters.
/// - `ON DELETE CASCADE` on messages and sync cursors.
const MIGRATION_V1: &str = concat!(
    meta_ddl!(),
    "
CREATE TABLE bonos (
  n INTEGER NOT NULL,
  k INTEGER NOT NULL,
  plan TEXT NOT NULL CHECK(plan IN ('free','paid')),
  id BLOB NOT NULL CHECK(length(id) = 32),
  status TEXT NOT NULL CHECK(status IN ('requested','included')),
  position INTEGER CHECK(position IS NULL OR (position >= 0 AND position < 1048576)),
  requested_at INTEGER NOT NULL,
  usable_at INTEGER,
  PRIMARY KEY(n, k),
  CHECK((status = 'included') = (position IS NOT NULL))
) STRICT;
CREATE TABLE slots (
  n INTEGER NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('mailbox','alias')),
  j INTEGER NOT NULL,
  slot_nul BLOB NOT NULL UNIQUE CHECK(length(slot_nul) = 32),
  status TEXT NOT NULL CHECK(status IN ('reserving','reserved','revealing','used','burned')),
  addr_key BLOB CHECK(addr_key IS NULL OR length(addr_key) = 32),
  round INTEGER CHECK(round IS NULL OR round >= 0),
  pending_name TEXT,
  reserve_attempts INTEGER NOT NULL DEFAULT 0,
  reveal_attempts INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY(n, kind, j),
  CHECK(status != 'used' OR addr_key IS NOT NULL),
  CHECK(status NOT IN ('reserved','revealing') OR round IS NOT NULL),
  CHECK(status != 'revealing' OR pending_name IS NOT NULL),
  CHECK(kind = 'mailbox' OR status NOT IN ('reserved','revealing')),
  CHECK(NOT (kind = 'mailbox' AND status = 'reserving' AND pending_name IS NULL)),
  CHECK(status NOT IN ('used','burned') OR pending_name IS NULL)
) STRICT;
CREATE TABLE addresses (
  addr_key BLOB PRIMARY KEY CHECK(length(addr_key) = 32),
  kind TEXT NOT NULL CHECK(kind IN ('mailbox','alias')),
  n INTEGER NOT NULL,
  j INTEGER NOT NULL,
  display TEXT NOT NULL,
  name TEXT,
  created_at INTEGER NOT NULL,
  UNIQUE(n, kind, j)
) STRICT;
CREATE TABLE messages (
  id INTEGER PRIMARY KEY,
  addr_key BLOB NOT NULL REFERENCES addresses(addr_key) ON DELETE CASCADE,
  server_id TEXT NOT NULL,
  received_at INTEGER NOT NULL,
  size_bucket INTEGER NOT NULL,
  raw BLOB NOT NULL,
  from_addr TEXT,
  subject TEXT,
  sent_at INTEGER,
  preview TEXT,
  is_read INTEGER NOT NULL DEFAULT 0,
  starred INTEGER NOT NULL DEFAULT 0,
  archived INTEGER NOT NULL DEFAULT 0,
  deleted INTEGER NOT NULL DEFAULT 0,
  UNIQUE(addr_key, server_id)
) STRICT;
CREATE INDEX messages_by_date ON messages(received_at DESC, id DESC);
CREATE TABLE sync_cursors (
  addr_key BLOB PRIMARY KEY REFERENCES addresses(addr_key) ON DELETE CASCADE,
  since TEXT NOT NULL
) STRICT;
CREATE TABLE skipped_messages (
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32) REFERENCES addresses(addr_key) ON DELETE CASCADE,
  server_id TEXT NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0,
  reason TEXT CHECK(reason IS NULL OR reason IN ('undecryptable','too-large','not-found','unparseable','failed')),
  last_at INTEGER NOT NULL,
  PRIMARY KEY(addr_key, server_id)
) STRICT;
CREATE TABLE chain_cursor (
  id INTEGER PRIMARY KEY CHECK(id = 1),
  min_leaf_count INTEGER NOT NULL DEFAULT 0 CHECK(min_leaf_count >= 0 AND min_leaf_count <= 1048576),
  behind_streak INTEGER NOT NULL DEFAULT 0
) STRICT;
INSERT INTO chain_cursor (id) VALUES (1);
CREATE TABLE journal (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  payload BLOB NOT NULL,
  started_at INTEGER NOT NULL
) STRICT;
"
);

/// v2, additive (no table rebuild, see the cascade warning): local "abandoned address" mark, in Unix seconds UTC
/// (`NULL` = active). The row is kept so its messages are not cascade-deleted.
const MIGRATION_V2: &str = "ALTER TABLE addresses ADD COLUMN abandoned_at INTEGER;";

/// v3, additive: messages sent from this device. Since v11 a copy of each delivered one also goes to the sender's own
/// address, so a restore with the 24 words brings them back (`sent_copies`); those sent before v11 live only here.
/// - `addr_key` is our sending address (cascade like `messages`; hidden, not deleted, when it is abandoned).
/// - `message_id` (16 bytes) makes the insert idempotent.
/// - `sent_at` is the client's clock at send time (unverified), in the e2e date range `0..2^53`.
/// - Byte limits mirror the e2e mail format (`mail/e2e.rs`): addresses up to 255, subject up to 1024, body up to
///   25 MiB. The store checks them first; the `CHECK`s are a backstop.
/// - `failure` is set exactly when `status = 'failed'`.
const MIGRATION_V3: &str = "
CREATE TABLE sent_messages (
  id INTEGER PRIMARY KEY,
  message_id BLOB NOT NULL UNIQUE CHECK(length(message_id) = 16),
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32) REFERENCES addresses(addr_key) ON DELETE CASCADE,
  from_addr TEXT NOT NULL CHECK(length(CAST(from_addr AS BLOB)) BETWEEN 1 AND 255),
  to_addr TEXT NOT NULL CHECK(length(CAST(to_addr AS BLOB)) BETWEEN 1 AND 255),
  subject TEXT NOT NULL CHECK(length(CAST(subject AS BLOB)) <= 1024),
  body TEXT NOT NULL CHECK(length(CAST(body AS BLOB)) <= 26214400),
  sent_at INTEGER NOT NULL CHECK(sent_at >= 0 AND sent_at <= 9007199254740991),
  status TEXT NOT NULL CHECK(status IN ('queued','sent','failed')),
  failure TEXT CHECK(failure IS NULL OR failure IN
    ('no-recipient','recipient-key','mailbox-full','rate-limited','too-large','network','chain-unavailable','failed')),
  CHECK((status = 'failed') = (failure IS NOT NULL))
) STRICT;
CREATE INDEX sent_messages_by_date ON sent_messages(sent_at DESC, id DESC);
CREATE INDEX sent_messages_by_sender ON sent_messages(addr_key, sent_at DESC, id DESC);
";

/// v4, additive: received end-to-end mail (`nightmail:e2e`, see `mail::inbox`). It goes in `messages` like SMTP mail,
/// as a MIME synthesised on arrival, plus what that MIME cannot say:
/// - `e2e` marks it; `sender_verified` says its signature, sender and recipient checked out (never set without `e2e`).
/// - `sender_addr_key` and `sender_message_id` identify it for deduplication; `sender_date` keeps the date the sender
///   wrote (unverified, up to 9999-12-31), since the MIME `Date` is the server's arrival time. These three are set
///   exactly when `e2e = 1`.
/// - At most one verified mail per (our address, sender `addrKey`, messageId): `messages_e2e_verified`.
/// - `e2e_dropped`: envelopes downloaded and not kept as a message (a duplicate, or an unverified copy the verified one
///   replaced), so sync does not download them again.
/// - `e2e_pending`: mail whose sender could not be looked up yet (the registry did not answer), with its plaintext,
///   to try again later; `next_at` in Unix seconds. (A sender the registry answered it does not have yet: v7.)
const MIGRATION_V4: &str = "
ALTER TABLE messages ADD COLUMN e2e INTEGER NOT NULL DEFAULT 0 CHECK(e2e IN (0, 1));
ALTER TABLE messages ADD COLUMN sender_verified INTEGER NOT NULL DEFAULT 0 CHECK(sender_verified IN (0, 1));
ALTER TABLE messages ADD COLUMN sender_addr_key BLOB CHECK(sender_addr_key IS NULL OR length(sender_addr_key) = 32);
ALTER TABLE messages ADD COLUMN sender_message_id BLOB
  CHECK(sender_message_id IS NULL OR length(sender_message_id) = 16);
ALTER TABLE messages ADD COLUMN sender_date INTEGER CHECK(
  (sender_date IS NULL OR (sender_date >= 0 AND sender_date <= 253402300799))
  AND (e2e = 1) = (sender_addr_key IS NOT NULL AND sender_message_id IS NOT NULL AND sender_date IS NOT NULL)
  AND (sender_verified = 0 OR e2e = 1));
CREATE UNIQUE INDEX messages_e2e_verified ON messages(addr_key, sender_addr_key, sender_message_id)
  WHERE sender_verified = 1;
CREATE INDEX messages_e2e ON messages(addr_key, sender_addr_key, sender_message_id) WHERE e2e = 1;
CREATE TABLE e2e_dropped (
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32) REFERENCES addresses(addr_key) ON DELETE CASCADE,
  server_id TEXT NOT NULL,
  PRIMARY KEY(addr_key, server_id)
) STRICT;
CREATE TABLE e2e_pending (
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32) REFERENCES addresses(addr_key) ON DELETE CASCADE,
  server_id TEXT NOT NULL,
  received_at INTEGER NOT NULL,
  size_bucket INTEGER NOT NULL,
  plaintext BLOB NOT NULL CHECK(length(plaintext) <= 26214400),
  attempts INTEGER NOT NULL CHECK(attempts >= 0),
  next_at INTEGER NOT NULL,
  PRIMARY KEY(addr_key, server_id)
) STRICT;
";

/// v5: mailboxes register in one transaction (`registerMailbox`), so the two-step states are gone. A database is bound
/// to one contract, and a reservation the old contract kept can never be finished in one step: such slots become
/// `burned` (their nullifier is spent and they hold no address). The `round` and `reveal_attempts` columns stay unused.
const MIGRATION_V5: &str = "
UPDATE slots SET status = 'burned', pending_name = NULL WHERE status IN ('reserved', 'revealing');
";

/// v6, additive: addresses the relayer reported as included in a block, before that block was final.
/// - `addresses.unconfirmed_since`: set while the app has not yet seen the address in the finalized state (Unix
///   seconds, chain time at the answer: the start of the wait before giving it up). `NULL` = confirmed, which every
///   address created before v6 was (they were reported only once final).
/// - `lost_addresses`: addresses that were shown as created and never appeared on the chain, so the user is told until
///   they close the notice. Only the text shown: the address row itself is gone. `retrying`: its slot went back to
///   `reserving`, so the app creates it again (1), or the slot was burned and it cannot be created with it (0).
const MIGRATION_V6: &str = "
ALTER TABLE addresses ADD COLUMN unconfirmed_since INTEGER;
CREATE TABLE lost_addresses (
  id INTEGER PRIMARY KEY,
  display TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('mailbox','alias')),
  retrying INTEGER NOT NULL CHECK(retrying IN (0, 1)),
  lost_at INTEGER NOT NULL
) STRICT;
";

/// v7, additive: received end-to-end mail whose sender was not in the registry yet. A new address is shown as ready
/// once its transaction is in a block, a few seconds before other apps see it (they read finalized blocks), so its
/// first mail can arrive before its sender can be found. Such a mail is stored unverified, shown as "checking sender",
/// and looked up again a few times (`mail::sync`) before its verdict is final.
/// - `sender_checks`: one row per message still being checked (`message_id`, deleted with it), with its plaintext (the
///   signed mail, to check it again) and the lookups done and due (`next_at`, Unix seconds). Only for `e2e` messages
///   with `sender_verified = 0`; the store keeps it so.
/// - `sender_checks_end_when_abandoned`: an abandoned address is no longer synced, so its checks end there (the mail
///   stays unverified and its plaintext is dropped), whatever path abandons it. A removed address or message takes its
///   checks with it (cascade).
const MIGRATION_V7: &str = "
CREATE TABLE sender_checks (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  plaintext BLOB NOT NULL CHECK(length(plaintext) <= 26214400),
  attempts INTEGER NOT NULL CHECK(attempts >= 0),
  next_at INTEGER NOT NULL
) STRICT;
CREATE TRIGGER sender_checks_end_when_abandoned AFTER UPDATE OF abandoned_at ON addresses
  WHEN NEW.abandoned_at IS NOT NULL
BEGIN
  DELETE FROM sender_checks WHERE message_id IN (SELECT id FROM messages WHERE addr_key = NEW.addr_key);
END;
";

/// v8: a new skip reason, `forged-sender` (mail that is not end-to-end yet claims to come from our mail domain; it is
/// dropped unseen, see `mail::sync`). The `CHECK` on `skipped_messages.reason` cannot be altered, so the table is
/// rebuilt with its rows. No table references it, so the `DROP` cascades nowhere.
const MIGRATION_V8: &str = "
CREATE TABLE skipped_messages_v8 (
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32) REFERENCES addresses(addr_key) ON DELETE CASCADE,
  server_id TEXT NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0,
  reason TEXT CHECK(reason IS NULL OR reason IN
    ('undecryptable','too-large','not-found','unparseable','failed','forged-sender')),
  last_at INTEGER NOT NULL,
  PRIMARY KEY(addr_key, server_id)
) STRICT;
INSERT INTO skipped_messages_v8 (addr_key, server_id, attempts, reason, last_at)
  SELECT addr_key, server_id, attempts, reason, last_at FROM skipped_messages;
DROP TABLE skipped_messages;
ALTER TABLE skipped_messages_v8 RENAME TO skipped_messages;
";

/// v9, additive: why a received end-to-end mail is not verified (`mail::e2e::SenderProblem`), so the app can tell a
/// mail that is proof of a forgery from one whose sender is only missing from the registry.
/// - `messages.sender_problem`: set only on `e2e` mail with `sender_verified = 0`. `wrong-recipient`,
///   `key-mismatch`, `bad-signature` and `undecodable` are final proof that the mail is not what it says;
///   `sender-not-found` is not (a new address on a slow network looks the same), and is also what a mail still being
///   checked carries. `NULL` on unverified e2e mail stored before v9: its reason was not kept, and the app treats it as
///   not authentic.
const MIGRATION_V9: &str = "
ALTER TABLE messages ADD COLUMN sender_problem TEXT CHECK(sender_problem IS NULL OR (
  sender_problem IN ('wrong-recipient','sender-not-found','key-mismatch','bad-signature','undecodable')
  AND e2e = 1 AND sender_verified = 0));
";

/// v10, additive: read marks waiting to reach the mail server, so a restore on another device shows the same
/// mail as read. One row per message whose read state the user changed and the server has not been told yet, with
/// the latest value and when it was set (`queued_at`, local Unix seconds). They go up in batches at random moments,
/// never as the user reads, and only once at least 5 minutes old (`mail::read_marks`). A removed message takes its
/// row with it (cascade).
const MIGRATION_V10: &str = "
CREATE TABLE read_marks (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  is_read INTEGER NOT NULL CHECK(is_read IN (0, 1)),
  queued_at INTEGER NOT NULL
) STRICT;
";

/// v11, additive: sent copies waiting to go to the sender's own address (`mail::sent_copies`), so a restore brings
/// «Sent» back. One row per sent message delivered and whose copy has not gone yet: the recipient's `addrKey` (the
/// sent message keeps only its text, and the copy rebuilds the very mail that was signed), when it was queued and
/// when it is due (local Unix seconds, a random moment between 5 minutes and 6 hours after the delivery), and the
/// failed tries so far. A deleted sent message takes its copy with it (cascade): what the user deletes before its copy
/// leaves never reaches the server. A delivered copy's row is deleted; one given up for good (the server refused it
/// for a reason that will not change) keeps its row with `gave_up_at` set, as a trace, and never goes.
///
/// `copy_read_marks`: the read mark each copy downloaded from the server still has to get there (as `read_marks`
/// does for `messages`), so the server never sees copies as the messages left unread for ever.
const MIGRATION_V11: &str = "
CREATE TABLE sent_copies (
  sent_id INTEGER PRIMARY KEY REFERENCES sent_messages(id) ON DELETE CASCADE,
  to_addr_key BLOB NOT NULL CHECK(length(to_addr_key) = 32),
  queued_at INTEGER NOT NULL,
  due_at INTEGER NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
  gave_up_at INTEGER
) STRICT;
CREATE TABLE copy_read_marks (
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32) REFERENCES addresses(addr_key) ON DELETE CASCADE,
  server_id TEXT NOT NULL,
  queued_at INTEGER NOT NULL,
  PRIMARY KEY(addr_key, server_id)
) STRICT;
";

/// v12, additive (copies batched per mailbox, real deletions, «copia completa»):
/// - `sent_messages.to_addr_key`: the recipient's `addrKey` (a copy rebuilds the very mail that was signed, and a
///   repack needs it after the copy row is gone). Backfilled here from the copies still waiting; older mail has none.
/// - `sent_messages.copied_at`: a copy holding the mail is on the server (its batch got a 200, or a copy holding it was
///   opened), local Unix seconds. `NULL`: not known to be there.
/// - `copy_envelopes` / `copy_members`: the copy envelopes seen on the server and the mails each holds. `opaque`: it
///   holds something this app could not read, so this app never repacks or deletes it.
/// - `deleted_sent`: sent mail the user deleted after it was sent (a tombstone, by Message-ID): never back in «Sent»,
///   and what makes a copy envelope's member dead. Nothing else does.
/// - `delete_marks`: envelopes (received mail and copies alike) to delete on the server, with the marks' clock
///   (`queued_at`, may be ahead: it waits until then). Backfilled here for the mail already deleted on this device, in
///   mailboxes not abandoned, each set ahead a random 0-60 min so they do not all leave at once. Those messages' read
///   marks go: an envelope about to be deleted is not marked read first.
/// - `repack_waits`: a copy envelope that still holds live mail next to a deleted one waits for these mails to be on
///   the server again (in a later batch) before it gets its delete mark.
/// - `relink_todo`: the envelopes set aside before v12 (`e2e_dropped`: copies seen and duplicates), to look at once
///   more during the next relists (one-time relink). Each row goes when handled.
const MIGRATION_V12: &str = "
ALTER TABLE sent_messages ADD COLUMN to_addr_key BLOB CHECK(to_addr_key IS NULL OR length(to_addr_key) = 32);
ALTER TABLE sent_messages ADD COLUMN copied_at INTEGER;
CREATE TABLE copy_envelopes (
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32) REFERENCES addresses(addr_key) ON DELETE CASCADE,
  server_id TEXT NOT NULL,
  opaque INTEGER NOT NULL DEFAULT 0 CHECK(opaque IN (0, 1)),
  PRIMARY KEY(addr_key, server_id)
) STRICT;
CREATE TABLE copy_members (
  addr_key BLOB NOT NULL,
  server_id TEXT NOT NULL,
  message_id BLOB NOT NULL CHECK(length(message_id) = 16),
  PRIMARY KEY(addr_key, server_id, message_id),
  FOREIGN KEY(addr_key, server_id) REFERENCES copy_envelopes(addr_key, server_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX copy_members_by_message ON copy_members(message_id);
CREATE TABLE deleted_sent (
  message_id BLOB PRIMARY KEY CHECK(length(message_id) = 16),
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32)
) STRICT;
CREATE TABLE delete_marks (
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32) REFERENCES addresses(addr_key) ON DELETE CASCADE,
  server_id TEXT NOT NULL,
  queued_at INTEGER NOT NULL,
  PRIMARY KEY(addr_key, server_id)
) STRICT;
CREATE TABLE repack_waits (
  addr_key BLOB NOT NULL,
  server_id TEXT NOT NULL,
  sent_id INTEGER NOT NULL REFERENCES sent_messages(id) ON DELETE CASCADE,
  PRIMARY KEY(addr_key, server_id, sent_id)
) STRICT;
CREATE INDEX repack_waits_by_sent ON repack_waits(sent_id);
CREATE TABLE relink_todo (
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32) REFERENCES addresses(addr_key) ON DELETE CASCADE,
  server_id TEXT NOT NULL,
  PRIMARY KEY(addr_key, server_id)
) STRICT;
UPDATE sent_messages SET to_addr_key = (SELECT c.to_addr_key FROM sent_copies c WHERE c.sent_id = sent_messages.id)
  WHERE id IN (SELECT sent_id FROM sent_copies);
INSERT INTO relink_todo (addr_key, server_id) SELECT addr_key, server_id FROM e2e_dropped WHERE true
  ON CONFLICT DO NOTHING;
INSERT INTO delete_marks (addr_key, server_id, queued_at)
  SELECT addr_key, server_id, CAST(strftime('%s', 'now') AS INTEGER) + abs(random() % 3601) FROM messages
  WHERE deleted = 1 AND addr_key NOT IN (SELECT addr_key FROM addresses WHERE abandoned_at IS NOT NULL)
  ON CONFLICT DO NOTHING;
DELETE FROM read_marks WHERE message_id IN (SELECT m.id FROM messages m JOIN delete_marks d
  ON d.addr_key = m.addr_key AND d.server_id = m.server_id);
";

/// v13, additive (conversations):
/// - `in_reply_to`: the `messageId` of the mail a mail answers (e2e mail version `0x04`, README §4.1), as the sender
///   wrote it. In `messages` only for end-to-end mail; mail stored before v13 has none (the synthesised MIME does not
///   carry it). In `sent_messages` because a retry and the sent copy sign the very same mail again.
/// - `thread_id`: the conversation a mail belongs to, in both tables. Every new row gets a fresh one from
///   `thread_seq` (the triggers); `store::threads` then joins it with the mail it answers and the mails that answer
///   it, only within one address of ours and one correspondent. Mail before v13 starts on its own.
const MIGRATION_V13: &str = "
ALTER TABLE messages ADD COLUMN in_reply_to BLOB
  CHECK(in_reply_to IS NULL OR (length(in_reply_to) = 16 AND e2e = 1));
ALTER TABLE sent_messages ADD COLUMN in_reply_to BLOB CHECK(in_reply_to IS NULL OR length(in_reply_to) = 16);
ALTER TABLE messages ADD COLUMN thread_id INTEGER;
ALTER TABLE sent_messages ADD COLUMN thread_id INTEGER;
CREATE TABLE thread_seq (
  id INTEGER PRIMARY KEY CHECK(id = 1),
  next INTEGER NOT NULL
) STRICT;
UPDATE messages SET thread_id = id;
UPDATE sent_messages SET thread_id = id + (SELECT coalesce(max(id), 0) FROM messages);
INSERT INTO thread_seq (id, next) VALUES (1, 1 + max(
  (SELECT coalesce(max(thread_id), 0) FROM messages), (SELECT coalesce(max(thread_id), 0) FROM sent_messages)));
CREATE TRIGGER messages_new_thread AFTER INSERT ON messages WHEN NEW.thread_id IS NULL BEGIN
  UPDATE messages SET thread_id = (SELECT next FROM thread_seq WHERE id = 1) WHERE id = NEW.id;
  UPDATE thread_seq SET next = next + 1 WHERE id = 1;
END;
CREATE TRIGGER sent_messages_new_thread AFTER INSERT ON sent_messages WHEN NEW.thread_id IS NULL BEGIN
  UPDATE sent_messages SET thread_id = (SELECT next FROM thread_seq WHERE id = 1) WHERE id = NEW.id;
  UPDATE thread_seq SET next = next + 1 WHERE id = 1;
END;
CREATE INDEX messages_by_thread ON messages(thread_id);
CREATE INDEX sent_messages_by_thread ON sent_messages(thread_id);
CREATE INDEX messages_by_answered ON messages(addr_key, in_reply_to) WHERE in_reply_to IS NOT NULL;
CREATE INDEX sent_messages_by_answered ON sent_messages(addr_key, in_reply_to) WHERE in_reply_to IS NOT NULL;
";

/// v14, additive (several recipients, e2e mail `0x05`): `sent_recipients`, every recipient of a sent
/// message in the order written (`position` 0 to 9), each with its own delivery: one envelope per recipient, the first
/// at once and the others at a random moment 5-60 s after it (`due_at`, local Unix seconds, set while one waits).
/// - `sent_messages.to_addr` / `to_addr_key` stay as the first recipient (position 0), which the triggers copy here
///   (on insert, and when its `addrKey` is learnt), so every older path that stores one recipient keeps working.
/// - `sent_messages.status` / `failure` become what the recipients add up to (`store::sent::settle`): `queued` while
///   one waits, else `failed` (the reason of the first that failed) while one failed, else `sent`.
/// - `reply_hidden`: this recipient's mail goes without `in_reply_to` (the id of the mail answered), as it was not
///   among those who had that mail (its sender and its list): someone added by hand gets a new mail, not that id.
/// - Backfilled with the one recipient of every message already stored.
/// - `failure` also knows `daily-limit` (the server wants a send stamp and there is none). The message's
///   own `sent_messages.failure` (v3) does not: it is `rate-limited` there (`store::sent::settle`), and the views read
///   the recipients'.
///
/// `send_stamps`: per bono leaf `(n, k)` and day (days since 1970 UTC by the mail server's clock), the
/// send number `next` that comes after every one already handed to the server with a send stamp. A number below it is
/// never proved again: its nullifier may be spent. Only today's and yesterday's rows are kept.
const MIGRATION_V14: &str = "
CREATE TABLE sent_recipients (
  sent_id INTEGER NOT NULL REFERENCES sent_messages(id) ON DELETE CASCADE,
  position INTEGER NOT NULL CHECK(position BETWEEN 0 AND 9),
  address TEXT NOT NULL CHECK(length(CAST(address AS BLOB)) BETWEEN 1 AND 255),
  addr_key BLOB CHECK(addr_key IS NULL OR length(addr_key) = 32),
  status TEXT NOT NULL CHECK(status IN ('queued','sent','failed')),
  failure TEXT CHECK(failure IS NULL OR failure IN
    ('no-recipient','recipient-key','mailbox-full','rate-limited','too-large','network','chain-unavailable','failed',
     'daily-limit')),
  due_at INTEGER CHECK(due_at IS NULL OR status = 'queued'),
  reply_hidden INTEGER NOT NULL DEFAULT 0 CHECK(reply_hidden IN (0, 1)),
  CHECK((status = 'failed') = (failure IS NOT NULL)),
  PRIMARY KEY(sent_id, position)
) STRICT;
CREATE UNIQUE INDEX sent_recipients_by_address ON sent_recipients(sent_id, address);
CREATE INDEX sent_recipients_by_key ON sent_recipients(addr_key) WHERE addr_key IS NOT NULL;
CREATE INDEX sent_recipients_due ON sent_recipients(due_at) WHERE due_at IS NOT NULL;
INSERT INTO sent_recipients (sent_id, position, address, addr_key, status, failure)
  SELECT id, 0, to_addr, to_addr_key, status, failure FROM sent_messages;
CREATE TRIGGER sent_messages_first_recipient AFTER INSERT ON sent_messages BEGIN
  INSERT INTO sent_recipients (sent_id, position, address, addr_key, status, failure)
    VALUES (NEW.id, 0, NEW.to_addr, NEW.to_addr_key, NEW.status, NEW.failure);
END;
CREATE TRIGGER sent_messages_first_recipient_key AFTER UPDATE OF to_addr_key ON sent_messages BEGIN
  UPDATE sent_recipients SET addr_key = NEW.to_addr_key WHERE sent_id = NEW.id AND position = 0;
END;
CREATE TABLE send_stamps (
  n INTEGER NOT NULL,
  k INTEGER NOT NULL,
  day INTEGER NOT NULL CHECK(day >= 0),
  next INTEGER NOT NULL CHECK(next >= 0),
  PRIMARY KEY(n, k, day)
) STRICT;
";

/// v15: the bulletin of news (`mail::bulletin`). Per mailbox, the tag key its server gave it, the id
/// of the server secret that key comes from and the minute up to which its news are settled.
const MIGRATION_V15: &str = "
CREATE TABLE bulletin_keys (
  addr_key BLOB PRIMARY KEY REFERENCES addresses(addr_key) ON DELETE CASCADE,
  key_id BLOB NOT NULL CHECK(length(key_id) = 8),
  key BLOB NOT NULL CHECK(length(key) = 32),
  checked INTEGER CHECK(checked IS NULL OR checked >= 0)
) STRICT;
";

/// v16: bono leaves expire and send numbers are per bono, not per leaf:
///
/// - `bonos.valid_until`: the last registry period the leaf is good in, read from the registry when the leaf is
///   found there; 4294967295 (`u32::MAX`) is a leaf from before periods, or one not included yet.
/// - `stamp_numbers` replaces `send_stamps`: a stamp's nullifier comes from the bono's secret, the day and the send
///   number, so every leaf of bono `n` (a renewal, a plan upgrade) shares one count per day. It starts from the
///   highest number any leaf of the bono had handed to the server.
const MIGRATION_V16: &str = "
ALTER TABLE bonos ADD COLUMN valid_until INTEGER NOT NULL DEFAULT 4294967295
  CHECK(valid_until BETWEEN 1 AND 4294967295);
CREATE TABLE stamp_numbers (
  n INTEGER NOT NULL,
  day INTEGER NOT NULL CHECK(day >= 0),
  next INTEGER NOT NULL CHECK(next >= 0),
  PRIMARY KEY(n, day)
) STRICT;
INSERT INTO stamp_numbers (n, day, next) SELECT n, day, max(next) FROM send_stamps GROUP BY n, day;
DROP TABLE send_stamps;
";

/// v17: what the registry has shown, pinned (`store::pins`):
///
/// - `registry_pins`: the record of every address a registry read showed, as first seen. The contract only inserts,
///   so a later read that changes or drops one is refused. `address` is set once this device uses the address as a
///   correspondent, so an alarm can name it.
/// - `key_alarms`: what the user is told when a read contradicts a pin, or when the mail server seals mail for one
///   of our mailboxes with a key that is not its own, or keeps refusing that mailbox's own signature. One row per kind and address; `dismissed` once its notice is
///   closed.
const MIGRATION_V17: &str = "
CREATE TABLE registry_pins (
  addr_key BLOB PRIMARY KEY CHECK(length(addr_key) = 32),
  kind TEXT NOT NULL CHECK(kind IN ('mailbox','alias')),
  enc_pk BLOB NOT NULL CHECK(length(enc_pk) = 32),
  auth_pk BLOB NOT NULL CHECK(length(auth_pk) = 32),
  rest BLOB NOT NULL CHECK(length(rest) = 32),
  first_seen INTEGER NOT NULL,
  address TEXT
) STRICT, WITHOUT ROWID;
CREATE TABLE key_alarms (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL CHECK(kind IN ('registry-changed','registry-missing','server-seal','server-auth')),
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32),
  address TEXT,
  own INTEGER NOT NULL CHECK(own IN (0, 1)),
  first_at INTEGER NOT NULL,
  last_at INTEGER NOT NULL,
  dismissed INTEGER NOT NULL DEFAULT 0 CHECK(dismissed IN (0, 1)),
  UNIQUE(kind, addr_key)
) STRICT;
";

/// v18: where a message that is not end-to-end mail came in by. `via_smtp` is 1 if the mail server said
/// it took the message on its own SMTP entrance (`origin: "smtp"` in the listing), 0 if it did not (anyone can hand
/// such a message to the anonymous delivery, with any `From`), and NULL on messages stored before this was kept and
/// on end-to-end mail, whose sender is checked by its signature.
const MIGRATION_V18: &str = "
ALTER TABLE messages ADD COLUMN via_smtp INTEGER CHECK(via_smtp IS NULL OR via_smtp IN (0, 1));
";

/// v19: private boxes (behind the experimental setting «Casilleros privados»; `crate::boxes`,
/// `mail::channels`). Nothing here is used while the setting is off.
/// - `channels_out`: the channel this address writes to one correspondent (`peer_key`, its `addrKey`): the write
///   capability at its current position, the read capability as offered (position 0) and whether the correspondent
///   has said it holds it (`acked`: only then is the channel written).
/// - `channels_in`: the channels correspondents offered this address: the read capability at its current position,
///   the name of the capability as offered (`cap_id`), the message being put together (`partial`, with the id of its
///   first box) and, once a newer offer replaced it, when (`retired_at`: read a while longer, then forgotten).
/// - `box_collects`: boxes read and stored here whose "I have it" has not reached the server yet.
/// - `box_receipts`: the last box of each mail written to a channel, until the server says it was collected (or it
///   is not in time, and the mail goes again to the public mailbox), with the signature that deletes it early.
const MIGRATION_V19: &str = "
CREATE TABLE channels_out (
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32) REFERENCES addresses(addr_key) ON DELETE CASCADE,
  peer_key BLOB NOT NULL CHECK(length(peer_key) = 32),
  write_cap BLOB NOT NULL CHECK(length(write_cap) = 96),
  offer BLOB NOT NULL CHECK(length(offer) = 64),
  acked INTEGER NOT NULL DEFAULT 0 CHECK(acked IN (0, 1)),
  created_at INTEGER NOT NULL,
  PRIMARY KEY(addr_key, peer_key)
) STRICT;
CREATE TABLE channels_in (
  id INTEGER PRIMARY KEY,
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32) REFERENCES addresses(addr_key) ON DELETE CASCADE,
  peer_key BLOB NOT NULL CHECK(length(peer_key) = 32),
  read_cap BLOB NOT NULL CHECK(length(read_cap) = 64),
  cap_id BLOB NOT NULL CHECK(length(cap_id) = 32),
  partial BLOB NOT NULL DEFAULT x'',
  first_box BLOB CHECK(first_box IS NULL OR length(first_box) = 32),
  created_at INTEGER NOT NULL,
  retired_at INTEGER,
  UNIQUE(addr_key, peer_key, cap_id)
) STRICT;
CREATE TABLE box_collects (
  box_id BLOB PRIMARY KEY CHECK(length(box_id) = 32),
  secret BLOB NOT NULL CHECK(length(secret) = 32),
  queued_at INTEGER NOT NULL
) STRICT;
CREATE TABLE box_receipts (
  box_id BLOB PRIMARY KEY CHECK(length(box_id) = 32),
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32),
  peer_key BLOB NOT NULL CHECK(length(peer_key) = 32),
  sent_id INTEGER NOT NULL REFERENCES sent_messages(id) ON DELETE CASCADE,
  position INTEGER NOT NULL,
  written_at INTEGER NOT NULL,
  tombstone BLOB NOT NULL CHECK(length(tombstone) = 64)
) STRICT;
";

/// v20: the profile's own channel (`mail::devices`, behind the same experimental setting as v19).
/// Nothing here is used while the setting is off.
/// - `device_sync`: one row, this installation's state of the channel (its SDS state, where it reads each day, the
///   other installations it knows), kept as one JSON document.
/// - `device_queue`: what the user did here (read marks, deletions) waiting to be told to the other installations.
const MIGRATION_V20: &str = "
CREATE TABLE device_sync (
  id INTEGER PRIMARY KEY CHECK(id = 1),
  state BLOB NOT NULL
) STRICT;
CREATE TABLE device_queue (
  seq INTEGER PRIMARY KEY,
  event BLOB NOT NULL
) STRICT;
";

/// v21: conversations that every installation, and a profile restored from its 24 words, can find again
/// (`mail::channels`, `mail::conversations`). It replaces the four tables of v19 (channels made at random by
/// their writer, collects and receipts), which held nothing but this channel's state.
/// - `conversations`: one of our addresses (`addr_key`) and a correspondent (`peer_key`). The channel we read is not
///   stored: it comes from the profile's seed. `peer_offer` is the one the correspondent gave us to write to it.
///   `read_since`: everything written before this moment has been read. `write_period`, `write_cap`: where we write
///   next. `told`: the other installations know it; `listed`: it is in the profile's sealed list on the server.
///   No foreign key to `addresses`: a restored profile learns its conversations before it recovers its addresses.
/// - `conversation_reads`: how far each week of a channel has been read, and the message being put together.
const MIGRATION_V21: &str = "
DROP TABLE box_receipts;
DROP TABLE box_collects;
DROP TABLE channels_in;
DROP TABLE channels_out;
CREATE TABLE conversations (
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32),
  peer_key BLOB NOT NULL CHECK(length(peer_key) = 32),
  peer_offer BLOB CHECK(peer_offer IS NULL OR length(peer_offer) = 64),
  read_since INTEGER NOT NULL DEFAULT 0,
  write_period INTEGER,
  write_cap BLOB CHECK(write_cap IS NULL OR length(write_cap) = 96),
  told INTEGER NOT NULL DEFAULT 0 CHECK(told IN (0, 1)),
  listed INTEGER NOT NULL DEFAULT 0 CHECK(listed IN (0, 1)),
  last_used INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(addr_key, peer_key)
) STRICT;
CREATE TABLE conversation_reads (
  addr_key BLOB NOT NULL,
  peer_key BLOB NOT NULL,
  period INTEGER NOT NULL,
  read_cap BLOB NOT NULL CHECK(length(read_cap) = 64),
  partial BLOB NOT NULL DEFAULT x'',
  first_box BLOB CHECK(first_box IS NULL OR length(first_box) = 32),
  PRIMARY KEY(addr_key, peer_key, period),
  FOREIGN KEY(addr_key, peer_key) REFERENCES conversations(addr_key, peer_key) ON DELETE CASCADE
) STRICT;
";

/// v22, additive (backpacks, `store::packs`): `messages.trimmed`, a mail that came in a backpack made without
/// attachments: its MIME keeps the headers of each attachment and not its content. One that brings the whole mail
/// later fills it in.
const MIGRATION_V22: &str = "
ALTER TABLE messages ADD COLUMN trimmed INTEGER NOT NULL DEFAULT 0 CHECK(trimmed IN (0, 1));
";

/// v23, additive (the server's drawer, `store::drawer`): the tranches of each mailbox's drawer gone through here and
/// still on the server. `whole`: everything in it is stored here.
const MIGRATION_V23: &str = "
CREATE TABLE drawer_tranches (
  addr_key BLOB NOT NULL REFERENCES addresses(addr_key) ON DELETE CASCADE,
  tranche TEXT NOT NULL,
  whole INTEGER NOT NULL CHECK(whole IN (0, 1)),
  PRIMARY KEY(addr_key, tranche)
) STRICT;
";

/// v24, additive (delivery receipts of the conversations through private boxes, `store::receipts`):
/// - `receipts_owed`: mails received in a conversation, by the sender's Message-ID, and whether it has been told that
///   they are here (`given`; by this installation or another, perhaps before the mail itself gets here).
/// - `receipts_unchecked`: receipts read from a conversation whose signature has not been checked yet.
/// - `sent_progress`: what is known of a mail of ours for one recipient once the server took it: when it was left in
///   its private boxes (`boxed_at`, the server's time) and whether the recipient's app was known then to send receipts
///   (`expected`), when its receipt was taken, and how the wait ended without one. It may come before the mail is in
///   «Sent»; it goes with it.
/// - `conversations.wrote`: an installation of ours has written in it, so a receipt may go on its own, at
///   `receipt_due`; `peer_receipts`: the correspondent's app sends receipts.
const MIGRATION_V24: &str = "
CREATE TABLE receipts_owed (
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32),
  peer_key BLOB NOT NULL CHECK(length(peer_key) = 32),
  message_id BLOB NOT NULL CHECK(length(message_id) = 16),
  at INTEGER NOT NULL,
  given INTEGER NOT NULL DEFAULT 0 CHECK(given IN (0, 1)),
  PRIMARY KEY(addr_key, peer_key, message_id)
) STRICT;
CREATE TABLE receipts_unchecked (
  id INTEGER PRIMARY KEY,
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32),
  peer_key BLOB NOT NULL CHECK(length(peer_key) = 32),
  block BLOB NOT NULL,
  at INTEGER NOT NULL
) STRICT;
CREATE TABLE sent_progress (
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32),
  peer_key BLOB NOT NULL CHECK(length(peer_key) = 32),
  message_id BLOB NOT NULL CHECK(length(message_id) = 16),
  at INTEGER NOT NULL,
  boxed_at INTEGER,
  expected INTEGER NOT NULL DEFAULT 0 CHECK(expected IN (0, 1)),
  received_at INTEGER,
  ended TEXT CHECK(ended IS NULL OR ended IN ('undelivered', 'unconfirmed')),
  PRIMARY KEY(addr_key, peer_key, message_id)
) STRICT;
CREATE TRIGGER sent_progress_goes AFTER DELETE ON sent_messages BEGIN
  DELETE FROM sent_progress WHERE message_id = OLD.message_id;
END;
ALTER TABLE conversations ADD COLUMN wrote INTEGER NOT NULL DEFAULT 0 CHECK(wrote IN (0, 1));
ALTER TABLE conversations ADD COLUMN receipt_due INTEGER;
ALTER TABLE conversations ADD COLUMN peer_receipts INTEGER NOT NULL DEFAULT 0 CHECK(peer_receipts IN (0, 1));
UPDATE conversations SET wrote = 1 WHERE EXISTS(
  SELECT 1 FROM sent_recipients r JOIN sent_messages s ON s.id = r.sent_id
  WHERE s.addr_key = conversations.addr_key AND r.addr_key = conversations.peer_key);
";

/// v25, additive (mail that leaves the server once every installation holds it, `store::held`):
/// - `messages.raw_digest`: the SHA-256 of `raw` as it was in memory when stored (`NULL` for what was stored before, or
///   brought by a copy), to read a message back.
/// - `held_units`: what the server holds that this installation holds too (`here`, read back) or knows another one
///   does; `first_at`: its first download, by the mail server's clock; `boxes`: of a message in boxes, each box's id
///   and collect secret.
/// - `unit_holders`: the other installations that said they hold a unit.
/// - `conversation_reads.run`: the boxes (id and collect secret) of the message being put together.
const MIGRATION_V25: &str = "
ALTER TABLE messages ADD COLUMN raw_digest BLOB;
ALTER TABLE conversation_reads ADD COLUMN run BLOB;
CREATE TABLE held_units (
  kind INTEGER NOT NULL CHECK(kind IN (1, 2, 3)),
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32),
  unit BLOB NOT NULL CHECK(length(unit) = 16),
  first_at INTEGER,
  here INTEGER NOT NULL DEFAULT 0 CHECK(here IN (0, 1)),
  told INTEGER NOT NULL DEFAULT 0 CHECK(told IN (0, 1)),
  boxes BLOB,
  noted_at INTEGER NOT NULL,
  PRIMARY KEY(kind, addr_key, unit)
) STRICT;
CREATE TABLE unit_holders (
  kind INTEGER NOT NULL,
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32),
  unit BLOB NOT NULL CHECK(length(unit) = 16),
  device BLOB NOT NULL CHECK(length(device) = 16),
  PRIMARY KEY(kind, addr_key, unit, device)
) STRICT;
";

/// v26, additive (the news of the private boxes, `mail::box_news`): `conversation_reads.news_until`, the mail server's
/// time (as a tranche of the news told it) at which that week of the channel had nothing left to read; 0: not known.
const MIGRATION_V26: &str = "
ALTER TABLE conversation_reads ADD COLUMN news_until INTEGER NOT NULL DEFAULT 0;
";

/// v27, additive (parcels of long mail, `store::parcels`): `parcel_out`, the parcels going up, by recipient of a sent
/// mail; `parcel_in`, the tickets read from a conversation; `parcel_piece`, the pieces downloaded of them.
const MIGRATION_V27: &str = "
CREATE TABLE parcel_out (
  id INTEGER PRIMARY KEY,
  sent_id INTEGER NOT NULL,
  position INTEGER NOT NULL,
  seed BLOB NOT NULL CHECK(length(seed) = 32),
  length INTEGER NOT NULL CHECK(length > 0),
  digest BLOB NOT NULL CHECK(length(digest) = 32),
  done BLOB NOT NULL,
  begun_at INTEGER NOT NULL,
  abandoned INTEGER NOT NULL DEFAULT 0 CHECK(abandoned IN (0, 1))
) STRICT;
CREATE UNIQUE INDEX parcel_out_going ON parcel_out (sent_id, position) WHERE abandoned = 0;
CREATE TRIGGER parcel_out_goes AFTER DELETE ON sent_messages BEGIN
  UPDATE parcel_out SET abandoned = 1 WHERE sent_id = OLD.id;
END;
CREATE TABLE parcel_in (
  id INTEGER PRIMARY KEY,
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32),
  peer_key BLOB NOT NULL CHECK(length(peer_key) = 32),
  first_box BLOB NOT NULL CHECK(length(first_box) = 32),
  ticket BLOB NOT NULL,
  run BLOB NOT NULL,
  server_at INTEGER,
  noted_at INTEGER NOT NULL,
  state INTEGER NOT NULL DEFAULT 0 CHECK(state IN (0, 1, 2)),
  tries INTEGER NOT NULL DEFAULT 0,
  next_try INTEGER NOT NULL DEFAULT 0,
  UNIQUE(addr_key, first_box)
) STRICT;
CREATE TABLE parcel_piece (
  parcel INTEGER NOT NULL,
  position INTEGER NOT NULL,
  bytes BLOB NOT NULL,
  PRIMARY KEY(parcel, position)
) STRICT;
";

/// v28 (the only mailbox envelope is the post-quantum one, `crate::envelope`; the registry's `encPk` is the hash of
/// an address's X-Wing key):
/// - `kem_keys`: the X-Wing keys the mail server handed out, each already checked against the `encPk` the registry
///   holds for its address (`mail::kem`). Whole groups are kept, not only the address written to, and no row carries
///   a date or an order: the table does not say who was written to, nor when.
/// - `kem_published`: for each of our own addresses, whether the mail server said it has its key and when to look
///   again (local Unix seconds).
/// - `addresses.outdated`: an address registered while `encPk` was an X25519 key. Nobody can write to it any more and
///   it cannot be changed (the registry only inserts): it stays here with its mail, and says so. Every address
///   present when this migration runs is one of those.
/// - `sent_recipients.failure` also knows `key-unavailable` (the mail server does not hand out the recipient's key
///   although the address exists) and `key-mismatch` (the key it hands out is not the one the registry names). The
///   `CHECK` cannot be altered, so the table is rebuilt with its rows; no table references it. The two triggers of
///   v14 that write to it are dropped first and created again. The message's own `sent_messages.failure` (v3) does
///   not know them: it is `recipient-key` there (`store::sent::settle`), and the views read the recipients'.
const MIGRATION_V28: &str = "
CREATE TABLE kem_keys (
  addr_key BLOB PRIMARY KEY CHECK(length(addr_key) = 32),
  public_key BLOB NOT NULL CHECK(length(public_key) = 1216)
) STRICT, WITHOUT ROWID;
CREATE TABLE kem_published (
  addr_key BLOB PRIMARY KEY CHECK(length(addr_key) = 32),
  confirmed INTEGER NOT NULL DEFAULT 0 CHECK(confirmed IN (0, 1)),
  check_at INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
ALTER TABLE addresses ADD COLUMN outdated INTEGER NOT NULL DEFAULT 0 CHECK(outdated IN (0, 1));
UPDATE addresses SET outdated = 1;
DROP TRIGGER sent_messages_first_recipient;
DROP TRIGGER sent_messages_first_recipient_key;
CREATE TABLE sent_recipients_v28 (
  sent_id INTEGER NOT NULL REFERENCES sent_messages(id) ON DELETE CASCADE,
  position INTEGER NOT NULL CHECK(position BETWEEN 0 AND 9),
  address TEXT NOT NULL CHECK(length(CAST(address AS BLOB)) BETWEEN 1 AND 255),
  addr_key BLOB CHECK(addr_key IS NULL OR length(addr_key) = 32),
  status TEXT NOT NULL CHECK(status IN ('queued','sent','failed')),
  failure TEXT CHECK(failure IS NULL OR failure IN
    ('no-recipient','recipient-key','mailbox-full','rate-limited','too-large','network','chain-unavailable','failed',
     'daily-limit','key-unavailable','key-mismatch')),
  due_at INTEGER CHECK(due_at IS NULL OR status = 'queued'),
  reply_hidden INTEGER NOT NULL DEFAULT 0 CHECK(reply_hidden IN (0, 1)),
  CHECK((status = 'failed') = (failure IS NOT NULL)),
  PRIMARY KEY(sent_id, position)
) STRICT;
INSERT INTO sent_recipients_v28 (sent_id, position, address, addr_key, status, failure, due_at, reply_hidden)
  SELECT sent_id, position, address, addr_key, status, failure, due_at, reply_hidden FROM sent_recipients;
DROP TABLE sent_recipients;
ALTER TABLE sent_recipients_v28 RENAME TO sent_recipients;
CREATE UNIQUE INDEX sent_recipients_by_address ON sent_recipients(sent_id, address);
CREATE INDEX sent_recipients_by_key ON sent_recipients(addr_key) WHERE addr_key IS NOT NULL;
CREATE INDEX sent_recipients_due ON sent_recipients(due_at) WHERE due_at IS NOT NULL;
CREATE TRIGGER sent_messages_first_recipient AFTER INSERT ON sent_messages BEGIN
  INSERT INTO sent_recipients (sent_id, position, address, addr_key, status, failure)
    VALUES (NEW.id, 0, NEW.to_addr, NEW.to_addr_key, NEW.status, NEW.failure);
END;
CREATE TRIGGER sent_messages_first_recipient_key AFTER UPDATE OF to_addr_key ON sent_messages BEGIN
  UPDATE sent_recipients SET addr_key = NEW.to_addr_key WHERE sent_id = NEW.id AND position = 0;
END;
";

/// v29 (copies of «Enviados» leave the server by the same rule as received mail, `store::held::SENT`): `held_units`
/// also knows kind 4, a copy envelope in a mailbox's list. The `CHECK` cannot be altered, so the table is rebuilt with
/// its rows; no table references it.
const MIGRATION_V29: &str = "
CREATE TABLE held_units_v29 (
  kind INTEGER NOT NULL CHECK(kind IN (1, 2, 3, 4)),
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32),
  unit BLOB NOT NULL CHECK(length(unit) = 16),
  first_at INTEGER,
  here INTEGER NOT NULL DEFAULT 0 CHECK(here IN (0, 1)),
  told INTEGER NOT NULL DEFAULT 0 CHECK(told IN (0, 1)),
  boxes BLOB,
  noted_at INTEGER NOT NULL,
  PRIMARY KEY(kind, addr_key, unit)
) STRICT;
INSERT INTO held_units_v29 (kind, addr_key, unit, first_at, here, told, boxes, noted_at)
  SELECT kind, addr_key, unit, first_at, here, told, boxes, noted_at FROM held_units;
DROP TABLE held_units;
ALTER TABLE held_units_v29 RENAME TO held_units;
";

/// v30 (marks of another installation for mail not downloaded here yet, `mail::devices`): kept here instead of in the
/// channel's state, so a mail they name is stored already read (or deleted, starred, archived) the moment it arrives
/// ([`super::devices`]). One row per mail; each field is the newest one heard (a deletion stays).
const MIGRATION_V30: &str = "
CREATE TABLE device_waiting (
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32),
  server_id TEXT NOT NULL,
  is_read INTEGER CHECK(is_read IN (0, 1)),
  deleted INTEGER NOT NULL DEFAULT 0 CHECK(deleted IN (0, 1)),
  starred INTEGER CHECK(starred IN (0, 1)),
  archived INTEGER CHECK(archived IN (0, 1)),
  at INTEGER NOT NULL,
  PRIMARY KEY(addr_key, server_id)
) STRICT;
";

/// v31:
/// - `sent_recipients.failure` also knows `cannot-store`: the server took the request but cannot keep the mail now,
///   apart from `chain-unavailable` (it could not check the address or the stamp). Rebuilt as in v28, its two
///   triggers dropped first and created again. The message's own `sent_messages.failure` (v3) does not know it: it is
///   `chain-unavailable` there (`store::sent::settle`), and the views read the recipients'.
/// - `parcel_in.copy_of`: a parcel that carries the copy of a long sent mail (`mail::send`), named by the server id of
///   the copy envelope whose batch holds its ticket; `NULL` for one read from a conversation. `state` also knows `3`:
///   the copy envelope left the server, and the parcel's pieces are to be erased. Rebuilt with its rows (the `CHECK`
///   cannot be altered); `parcel_piece` names it by id, which is kept.
const MIGRATION_V31: &str = "
DROP TRIGGER sent_messages_first_recipient;
DROP TRIGGER sent_messages_first_recipient_key;
CREATE TABLE sent_recipients_v31 (
  sent_id INTEGER NOT NULL REFERENCES sent_messages(id) ON DELETE CASCADE,
  position INTEGER NOT NULL CHECK(position BETWEEN 0 AND 9),
  address TEXT NOT NULL CHECK(length(CAST(address AS BLOB)) BETWEEN 1 AND 255),
  addr_key BLOB CHECK(addr_key IS NULL OR length(addr_key) = 32),
  status TEXT NOT NULL CHECK(status IN ('queued','sent','failed')),
  failure TEXT CHECK(failure IS NULL OR failure IN
    ('no-recipient','recipient-key','mailbox-full','rate-limited','too-large','network','chain-unavailable','failed',
     'daily-limit','key-unavailable','key-mismatch','cannot-store')),
  due_at INTEGER CHECK(due_at IS NULL OR status = 'queued'),
  reply_hidden INTEGER NOT NULL DEFAULT 0 CHECK(reply_hidden IN (0, 1)),
  CHECK((status = 'failed') = (failure IS NOT NULL)),
  PRIMARY KEY(sent_id, position)
) STRICT;
INSERT INTO sent_recipients_v31 (sent_id, position, address, addr_key, status, failure, due_at, reply_hidden)
  SELECT sent_id, position, address, addr_key, status, failure, due_at, reply_hidden FROM sent_recipients;
DROP TABLE sent_recipients;
ALTER TABLE sent_recipients_v31 RENAME TO sent_recipients;
CREATE UNIQUE INDEX sent_recipients_by_address ON sent_recipients(sent_id, address);
CREATE INDEX sent_recipients_by_key ON sent_recipients(addr_key) WHERE addr_key IS NOT NULL;
CREATE INDEX sent_recipients_due ON sent_recipients(due_at) WHERE due_at IS NOT NULL;
CREATE TRIGGER sent_messages_first_recipient AFTER INSERT ON sent_messages BEGIN
  INSERT INTO sent_recipients (sent_id, position, address, addr_key, status, failure)
    VALUES (NEW.id, 0, NEW.to_addr, NEW.to_addr_key, NEW.status, NEW.failure);
END;
CREATE TRIGGER sent_messages_first_recipient_key AFTER UPDATE OF to_addr_key ON sent_messages BEGIN
  UPDATE sent_recipients SET addr_key = NEW.to_addr_key WHERE sent_id = NEW.id AND position = 0;
END;
CREATE TABLE parcel_in_v31 (
  id INTEGER PRIMARY KEY,
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32),
  peer_key BLOB NOT NULL CHECK(length(peer_key) = 32),
  first_box BLOB NOT NULL CHECK(length(first_box) = 32),
  ticket BLOB NOT NULL,
  run BLOB NOT NULL,
  server_at INTEGER,
  noted_at INTEGER NOT NULL,
  state INTEGER NOT NULL DEFAULT 0 CHECK(state IN (0, 1, 2, 3)),
  tries INTEGER NOT NULL DEFAULT 0,
  next_try INTEGER NOT NULL DEFAULT 0,
  copy_of TEXT,
  UNIQUE(addr_key, first_box)
) STRICT;
INSERT INTO parcel_in_v31 (id, addr_key, peer_key, first_box, ticket, run, server_at, noted_at, state, tries, next_try)
  SELECT id, addr_key, peer_key, first_box, ticket, run, server_at, noted_at, state, tries, next_try FROM parcel_in;
DROP TABLE parcel_in;
ALTER TABLE parcel_in_v31 RENAME TO parcel_in;
CREATE INDEX parcel_in_copies ON parcel_in(addr_key, copy_of) WHERE copy_of IS NOT NULL;
";

/// The bytes of a JSON array of numbers (`[1,2,…]`, as `serde` wrote them in v20's state) at `$path` of `$json`
/// (MIGRATION_V32).
macro_rules! json_bytes {
    ($json:literal, $path:literal) => {
        concat!(
            "(SELECT unhex(group_concat(printf('%02x', b.value), '' ORDER BY b.key)) FROM json_each(",
            $json,
            ", '",
            $path,
            "') b)"
        )
    };
}

/// v32: the profile channel's state (`mail::devices`, v20) in tables of its own instead of
/// one JSON document written whole at every round. Only what changed is written ([`super::devices`]), and the marks
/// of each mail are asked one by one. The state there is carried over, piece by piece; `device_queue` (v20) and
/// `device_waiting` (v30) stay as they are.
/// - `device_sync`: one row, SDS's identity and clocks (`me`, `lamport`, `sequence`, `owes_ack`), the bono lane, from
///   when sent mails are told (`sent_since`), the last `Hello` and the last write the server took.
/// - `device_log`, `device_pending`, `device_outgoing` and its `device_acks`, `device_heard`: SDS's log, the
///   messages held back, ours waiting to be acknowledged (who surely has each, and how many filters held it) and the
///   participants heard from. Where a message can be read again is `day` and `idx` (both or neither).
/// - `device_peers`, `device_ghosts`: the other installations, and those that may come back until `until`.
/// - `device_days`: per day of the channel, the next box to read and when it had nothing left (`clean`).
/// - `device_marks`: the Lamport clock and sender of the last mark taken for a mail (`kind` 0: read or deleted,
///   1: starred, 2: archived), and when. A key of v20 that may be either a read mark of a mailbox beginning with 0xaf or
///   an archiving is the read mark if that mailbox is ours.
/// - `device_announced`: the sent mails already told, in order (`rowid`).
const MIGRATION_V32: &str = concat!(
    "
CREATE TABLE device_sync_v32 (
  id INTEGER PRIMARY KEY CHECK(id = 1),
  me BLOB NOT NULL CHECK(length(me) = 16),
  lamport INTEGER NOT NULL,
  sequence INTEGER NOT NULL,
  owes_ack INTEGER NOT NULL CHECK(owes_ack IN (0, 1)),
  lane INTEGER NOT NULL CHECK(lane BETWEEN 0 AND 255),
  sent_since INTEGER NOT NULL,
  hello_at INTEGER NOT NULL,
  wrote_at INTEGER NOT NULL
) STRICT;
CREATE TABLE device_log (
  id BLOB PRIMARY KEY CHECK(length(id) = 16),
  sender BLOB NOT NULL CHECK(length(sender) = 16),
  lamport INTEGER NOT NULL,
  day INTEGER,
  idx INTEGER,
  at INTEGER NOT NULL,
  CHECK((day IS NULL) = (idx IS NULL))
) STRICT;
CREATE TABLE device_pending (
  id BLOB PRIMARY KEY CHECK(length(id) = 16),
  message BLOB NOT NULL,
  first_seen INTEGER NOT NULL,
  day INTEGER,
  idx INTEGER,
  CHECK((day IS NULL) = (idx IS NULL))
) STRICT;
CREATE TABLE device_outgoing (
  id BLOB PRIMARY KEY CHECK(length(id) = 16),
  message BLOB NOT NULL,
  created_at INTEGER NOT NULL,
  published_at INTEGER
) STRICT;
CREATE TABLE device_acks (
  id BLOB NOT NULL REFERENCES device_outgoing(id) ON DELETE CASCADE,
  peer BLOB NOT NULL CHECK(length(peer) = 16),
  acked INTEGER NOT NULL CHECK(acked IN (0, 1)),
  hits INTEGER NOT NULL DEFAULT 0 CHECK(hits BETWEEN 0 AND 255),
  PRIMARY KEY(id, peer)
) STRICT;
CREATE TABLE device_heard (
  id BLOB PRIMARY KEY CHECK(length(id) = 16),
  last_seen INTEGER NOT NULL
) STRICT;
CREATE TABLE device_peers (
  id BLOB PRIMARY KEY CHECK(length(id) = 16),
  lane INTEGER NOT NULL CHECK(lane BETWEEN 0 AND 255),
  last_seen INTEGER NOT NULL,
  name TEXT NOT NULL DEFAULT ''
) STRICT;
CREATE TABLE device_ghosts (
  id BLOB PRIMARY KEY CHECK(length(id) = 16),
  until INTEGER NOT NULL
) STRICT;
CREATE TABLE device_days (
  day INTEGER PRIMARY KEY,
  next INTEGER NOT NULL DEFAULT 0,
  clean INTEGER
) STRICT;
CREATE TABLE device_marks (
  addr_key BLOB NOT NULL CHECK(length(addr_key) = 32),
  server_id TEXT NOT NULL,
  kind INTEGER NOT NULL CHECK(kind IN (0, 1, 2)),
  lamport INTEGER NOT NULL,
  sender BLOB NOT NULL CHECK(length(sender) = 16),
  at INTEGER NOT NULL,
  PRIMARY KEY(addr_key, server_id, kind)
) STRICT;
CREATE INDEX device_marks_by_age ON device_marks(at);
CREATE TABLE device_announced (
  message_id BLOB PRIMARY KEY CHECK(length(message_id) = 16)
) STRICT;
CREATE TEMP TABLE v20_state AS SELECT CAST(state AS TEXT) AS j FROM device_sync WHERE json_valid(CAST(state AS TEXT));
INSERT INTO device_sync_v32 (id, me, lamport, sequence, owes_ack, lane, sent_since, hello_at, wrote_at)
  SELECT 1, ", json_bytes!("s.j", "$.sds.me"), ", s.j ->> '$.sds.lamport', s.j ->> '$.sds.sequence',
    s.j ->> '$.sds.owes_ack', s.j ->> '$.lane', s.j ->> '$.sent_since', s.j ->> '$.hello_at',
    COALESCE(s.j ->> '$.wrote_at', 0)
  FROM v20_state s;
INSERT INTO device_log (id, sender, lamport, day, idx, at)
  SELECT ", json_bytes!("e.value", "$.id"), ", ", json_bytes!("e.value", "$.sender"), ", e.value ->> '$.lamport',
    e.value ->> '$.hint.day', e.value ->> '$.hint.index', e.value ->> '$.at'
  FROM v20_state s, json_each(s.j, '$.sds.log') e WHERE true ORDER BY e.key
  ON CONFLICT DO NOTHING;
INSERT INTO device_pending (id, message, first_seen, day, idx)
  SELECT substr(unhex(e.value ->> '$.bytes'), 18, 16), unhex(e.value ->> '$.bytes'), e.value ->> '$.first_seen',
    e.value ->> '$.hint.day', e.value ->> '$.hint.index'
  FROM v20_state s, json_each(s.j, '$.sds.pending') e WHERE true ORDER BY e.key
  ON CONFLICT DO NOTHING;
INSERT INTO device_outgoing (id, message, created_at, published_at)
  SELECT ", json_bytes!("e.value", "$.id"), ", unhex(e.value ->> '$.bytes'), e.value ->> '$.created_at',
    e.value ->> '$.published_at'
  FROM v20_state s, json_each(s.j, '$.sds.outgoing') e WHERE true ORDER BY e.key
  ON CONFLICT DO NOTHING;
INSERT INTO device_acks (id, peer, acked, hits)
  SELECT ", json_bytes!("e.value", "$.id"), ", ", json_bytes!("a.value", "$"), ", 1, 0
  FROM v20_state s, json_each(s.j, '$.sds.outgoing') e, json_each(e.value, '$.acked_by') a WHERE true
  ON CONFLICT DO NOTHING;
INSERT INTO device_acks (id, peer, acked, hits)
  SELECT ", json_bytes!("e.value", "$.id"), ", ", json_bytes!("h.value", "$[0]"), ", 0, h.value ->> '$[1]'
  FROM v20_state s, json_each(s.j, '$.sds.outgoing') e, json_each(e.value, '$.bloom_hits') h WHERE true
  ON CONFLICT(id, peer) DO UPDATE SET hits = excluded.hits;
INSERT INTO device_heard (id, last_seen)
  SELECT ", json_bytes!("e.value", "$.id"), ", e.value ->> '$.last_seen'
  FROM v20_state s, json_each(s.j, '$.sds.peers') e WHERE true ORDER BY e.key
  ON CONFLICT DO NOTHING;
INSERT INTO device_peers (id, lane, last_seen, name)
  SELECT unhex(e.key), e.value ->> '$.lane', e.value ->> '$.last_seen', COALESCE(e.value ->> '$.name', '')
  FROM v20_state s, json_each(s.j, '$.peers') e;
INSERT INTO device_ghosts (id, until)
  SELECT unhex(e.key), e.value FROM v20_state s, json_each(s.j, '$.ghosts') e;
INSERT INTO device_days (day, next)
  SELECT CAST(e.key AS INTEGER), e.value FROM v20_state s, json_each(s.j, '$.days') e;
INSERT INTO device_days (day, clean)
  SELECT CAST(e.key AS INTEGER), e.value FROM v20_state s, json_each(s.j, '$.clean') e WHERE true
  ON CONFLICT(day) DO UPDATE SET clean = excluded.clean;
INSERT INTO device_marks (addr_key, server_id, kind, lamport, sender, at)
  SELECT unhex(substr(m.key, m.skip + 1, 64)), substr(m.key, m.skip + 65), m.kind, m.value ->> '$[0]', ",
    json_bytes!("m.value", "$[1]"), ", m.value ->> '$[2]'
  FROM (SELECT k.key, k.value, k.kind, CASE k.kind WHEN 0 THEN 0 ELSE 2 END AS skip
        FROM (SELECT e.key, e.value,
                CASE WHEN substr(e.key, 1, 2) = 'sf' THEN 1
                     WHEN substr(e.key, 1, 2) = 'af'
                       AND NOT EXISTS (SELECT 1 FROM addresses WHERE addr_key = unhex(substr(e.key, 1, 64))) THEN 2
                     ELSE 0 END AS kind
              FROM v20_state s, json_each(s.j, '$.marks') e) k) m
  WHERE length(unhex(substr(m.key, m.skip + 1, 64))) = 32
  ON CONFLICT DO NOTHING;
INSERT INTO device_announced (message_id)
  SELECT ", json_bytes!("e.value", "$"), "
  FROM v20_state s, json_each(s.j, '$.announced') e WHERE true ORDER BY e.key
  ON CONFLICT DO NOTHING;
DROP TABLE v20_state;
DROP TABLE device_sync;
ALTER TABLE device_sync_v32 RENAME TO device_sync;
"
);

/// v33: `device_signed_out`, the installations this one signed out (or heard were signed out), and until
/// when (this computer's clock): what they still write is not taken, and they are told again.
const MIGRATION_V33: &str = "
CREATE TABLE device_signed_out (
  id BLOB PRIMARY KEY CHECK(length(id) = 16),
  until INTEGER NOT NULL
) STRICT;
";

/// v34: every installation signs what it writes in the profile's channel with a key of its own
/// (`crate::sds`), and its id follows from that key. `device_sync` keeps the key (`sign_key`, the secret half) in place
/// of the id, and no longer a sequence number (a message's id is a hash of its content). Nothing of the old format is
/// carried over: this installation starts in the channel as a new one, with a new id, so SDS's state and everything
/// that names an installation by its old id go. What was queued to be told, the marks and the sent mails already told
/// stay.
const MIGRATION_V34: &str = "
DROP TABLE device_sync;
CREATE TABLE device_sync (
  id INTEGER PRIMARY KEY CHECK(id = 1),
  sign_key BLOB NOT NULL CHECK(length(sign_key) = 32),
  lamport INTEGER NOT NULL,
  owes_ack INTEGER NOT NULL CHECK(owes_ack IN (0, 1)),
  lane INTEGER NOT NULL CHECK(lane BETWEEN 0 AND 255),
  sent_since INTEGER NOT NULL,
  hello_at INTEGER NOT NULL,
  wrote_at INTEGER NOT NULL
) STRICT;
DELETE FROM device_acks;
DELETE FROM device_outgoing;
DELETE FROM device_pending;
DELETE FROM device_log;
DELETE FROM device_heard;
DELETE FROM device_peers;
DELETE FROM device_ghosts;
DELETE FROM device_signed_out;
DELETE FROM device_days;
";

/// v35: `sender_proofs`, the signed mail of each end-to-end mail whose sender was verified, kept so that
/// a copy of the history carries it and whoever restores the copy checks the signature again instead of taking the
/// copy's word for it. Gone with its message.
const MIGRATION_V35: &str = "
CREATE TABLE sender_proofs (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  plaintext BLOB NOT NULL CHECK(length(plaintext) <= 26214400)
) STRICT;
";

/// v36: `box_leaves`, the boxes this installation may collect from the server (`store::held`), each
/// with the secret that collects it and a moment of its own for it (`leave_at`, this computer's clock), drawn far
/// from the moment it was read and from the others'. Kept here so that the moments outlive the session.
const MIGRATION_V36: &str = "
CREATE TABLE box_leaves (
  box_id BLOB PRIMARY KEY CHECK(length(box_id) = 32),
  secret BLOB NOT NULL CHECK(length(secret) = 32),
  leave_at INTEGER NOT NULL
) STRICT;
";

pub(super) const MIGRATIONS: &[&str] = &[
    MIGRATION_V1,
    MIGRATION_V2,
    MIGRATION_V3,
    MIGRATION_V4,
    MIGRATION_V5,
    MIGRATION_V6,
    MIGRATION_V7,
    MIGRATION_V8,
    MIGRATION_V9,
    MIGRATION_V10,
    MIGRATION_V11,
    MIGRATION_V12,
    MIGRATION_V13,
    MIGRATION_V14,
    MIGRATION_V15,
    MIGRATION_V16,
    MIGRATION_V17,
    MIGRATION_V18,
    MIGRATION_V19,
    MIGRATION_V20,
    MIGRATION_V21,
    MIGRATION_V22,
    MIGRATION_V23,
    MIGRATION_V24,
    MIGRATION_V25,
    MIGRATION_V26,
    MIGRATION_V27,
    MIGRATION_V28,
    MIGRATION_V29,
    MIGRATION_V30,
    MIGRATION_V31,
    MIGRATION_V32,
    MIGRATION_V33,
    MIGRATION_V34,
    MIGRATION_V35,
    MIGRATION_V36,
];

pub(super) fn version(conn: &Connection) -> Result<u32> {
    Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}

/// Applies the migrations newer than the current version, each in its own transaction. The list is injectable so
/// v2 and failures can be tested.
pub(super) fn migrate_with(conn: &Connection, migrations: &[&str]) -> Result<()> {
    let current = version(conn)? as usize;
    if current > migrations.len() {
        return Err(StoreError::SchemaTooNew);
    }
    for (index, sql) in migrations.iter().enumerate().skip(current) {
        apply(conn, sql, index + 1)?;
    }
    Ok(())
}

/// One migration: `BEGIN IMMEDIATE` (write lock from the start), re-read `user_version` inside the transaction
/// (another process may have migrated meanwhile, in which case it is not repeated), run the SQL and bump the
/// version. SQL that ends the transaction itself (`COMMIT`) is an error.
pub(super) fn apply(conn: &Connection, sql: &str, new_version: usize) -> Result<()> {
    conn.execute_batch("BEGIN IMMEDIATE;")?;
    match apply_in_transaction(conn, sql, new_version) {
        Ok(()) => Ok(conn.execute_batch("COMMIT;")?),
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK;");
            Err(e)
        }
    }
}

fn apply_in_transaction(conn: &Connection, sql: &str, new_version: usize) -> Result<()> {
    if version(conn)? as usize >= new_version {
        return Ok(());
    }
    // The newline and `;` stop a trailing SQL comment from swallowing what follows.
    conn.execute_batch(&format!(
        "{sql}
;"
    ))?;
    if conn.is_autocommit() {
        return Err(StoreError::Db);
    }
    conn.execute_batch(&format!("PRAGMA user_version = {new_version};"))?;
    Ok(())
}

/// Whether the error is "file is not a database (or the key does not open it)".
pub(super) fn is_not_a_database(e: &rusqlite::Error) -> bool {
    e.sqlite_error_code() == Some(ErrorCode::NotADatabase)
}
