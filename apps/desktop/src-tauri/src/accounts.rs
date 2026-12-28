//! Several accounts in one installation (debug builds, where the profile folder is known).
//!
//! One folder is one account: `seed.v1`, `attempts.v1`, `instance.lock` and `networks/<network>/<contract>/` (mail
//! database and wallet). The profile folder itself is account 1, exactly as before: nothing is moved or migrated.
//! Further accounts live in `<profile>/accounts/<id>/`, where `<id>` is 32 lowercase hex characters generated here.
//!
//! `<profile>/current-account` names the account to open. Missing, unreadable, malformed or pointing at a folder that
//! does not exist: account 1. It is read at startup and again each time another account opens in the same window:
//! switching writes this file, closes the open account and reads the accounts again ([`Accounts::at_startup`]).
//!
//! `<profile>/last-entered-account` names the account entered most recently: its session opened (unlocked with the
//! password, or created or restored). The list marks it ("Usado recientemente"), not the one merely chosen in
//! `current-account`, which only says what opens next. Missing (an installation from before this file, or nothing
//! entered yet): the open account is marked, as before. Empty, malformed or naming an account that is not listed: none
//! is marked until the next one is entered. Deleting the account it names empties it (removing it would mark the open
//! account again).
//!
//! Ids coming from the UI are only accepted with that exact shape (or `main`), so no path is ever taken from the UI
//! and `..`, `/` or `\` cannot reach the file system. Only accounts with a `seed.v1` are listed: a folder prepared for
//! a new account that was then abandoned stays hidden, and if it holds nothing but `instance.lock` (and its
//! `account-network`) it is removed at the next startup.
//!
//! Each account works on one network, chosen on "Nuevo perfil" before it has a seed and never changed afterwards:
//! `account-network` in its folder (for account 1, the profile folder) holds the network's id
//! ([`Network::id`](crate::protocol::Network)). Missing, with a seed (every account created before this file existed):
//! the local network, exactly as those accounts always opened ([`crate::network::LEGACY`], frozen). Missing, without a
//! seed (account 1 of a first run): [`crate::network::FIRST_RUN`]. Creating or restoring a seed writes it first if it
//! is missing ([`pin_network`]), so every account with a seed made from then on has its network written down; the
//! accounts that already have a seed are never given one.
//! Anything else in it (an unknown id, not a plain file, unreadable) is never guessed: the account does not open
//! ([`read_network`]). Each network keeps its data apart under `networks/<network>/`, so the same seed on two networks
//! never mixes them.
//!
//! An account may have a name, chosen when creating or restoring it or later in Settings: `account-name` in its folder
//! (for account 1, the profile folder). It is stored without encryption, because the list shows it before unlocking. It
//! is only ever read as text and cleaned again on reading (see [`clean_name`]): it never becomes part of a path.
//!
//! Without a name the UI shows the automatic one, "Perfil N" or "Profile N" in the language of the moment. Its number is
//! fixed the first time the account is named (also when left empty): `account-number` keeps it, so it does not change
//! when other accounts are removed. Before that file existed the UI saved the automatic name as text in `account-name`;
//! a name that is exactly `Perfil <n>` or `Profile <n>` is therefore read as the automatic one with that number, whoever
//! wrote it (see [`auto_number_in`]). Neither file (account 1 from before names existed, or saving failed): the number
//! is [`AccountView::number`], the place in the list, and for accounts other than 1 it is fixed at the next startup.
//!
//! Deleting an account (see [`Accounts::prepare_delete`] and [`Accounts::delete`]) removes only that account's files on
//! this device, by validated id, never by a path or a name from the UI. An account under `accounts/` loses its whole
//! folder; account 1 only what is its own in the profile folder ([`MAIN_OWNED`]), never `accounts/`, `current-account`
//! or anything unknown. Links are never followed: `accounts/` and the account's folder must be real folders, and a link
//! inside is removed as a link. The account's lock is held throughout (taken here, or the one this process holds as its
//! open account), so an account open in another window is not touched. The seed goes last but one, and right before it
//! the databases: if anything fails before, the account is still listed, opens with the same password and the deletion
//! can be repeated. It is then the same installation as it was, and one signed out from another device still knows it
//! (`mail::devices::SIGNED_OUT` is in the database): without its database it would come in as a new one.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use ts_rs::TS;

use crate::crypto::random_bytes;
use crate::fsutil;
use crate::instance::{LOCK_FILE_NAME, LockError, ProfileLock};
use crate::keys::{self, ATTEMPTS_FILE_NAME, KeyError, SEED_FILE_NAME};
use crate::protocol::Network;

/// Folder, inside the profile, that holds the accounts after the first.
pub const ACCOUNTS_DIR: &str = "accounts";
/// File, inside the profile, naming the account to open at startup.
pub const CURRENT_FILE: &str = "current-account";
/// File, inside the profile, naming the account entered most recently (see the module docs).
pub const LAST_ENTERED_FILE: &str = "last-entered-account";
/// File, inside an account's folder, with the name chosen for it.
pub const NAME_FILE: &str = "account-name";
/// File, inside an account's folder, with the number of its automatic name ("Perfil 4"), fixed once written.
pub const NUMBER_FILE: &str = "account-number";
/// File, inside an account's folder, with the id of the network it works on (see the module docs).
pub const NETWORK_FILE: &str = "account-network";
/// Longest name, in characters (Unicode scalar values) after cleaning.
pub const MAX_NAME_CHARS: usize = 40;
/// Longer input is refused before looking at it (40 characters of 4 bytes each, with room for spaces to trim).
const MAX_NAME_INPUT_BYTES: usize = 1024;
/// Id of account 1 (the profile folder itself).
pub const MAIN_ID: &str = "main";
/// Random bytes in a new account id (32 hex characters).
const ID_BYTES: usize = 16;
/// Small files here are a few dozen bytes (a name, at most 160): anything longer is not read in full.
const MAX_SMALL_FILE: u64 = 256;
/// Folder, inside an account's folder, with the mail database and the wallet of each network (`AppConfig::scope_dir`).
pub const NETWORKS_DIR: &str = "networks";
/// The mail database of a network (`AppConfig::store_path`).
pub const DATABASE_FILE: &str = "mail.db";
/// File, inside the profile, asking to show the profile list first: written after deleting the open account, read and
/// removed when the next account opens.
pub const SHOW_ACCOUNTS_FILE: &str = "show-accounts";
/// What belongs to account 1 in the profile folder (plus the temp files of those files, and its `instance.lock`, which
/// stays). Everything else there (`accounts/`, `current-account`, `last-entered-account`, anything unknown) is left
/// alone.
pub const MAIN_OWNED: &[&str] = &[SEED_FILE_NAME, ATTEMPTS_FILE_NAME, NAME_FILE, NUMBER_FILE, NETWORK_FILE, NETWORKS_DIR];

/// An account: the profile folder itself or one under `accounts/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountId {
    Main,
    Extra(String),
}

impl AccountId {
    /// Accepts `main` or exactly 32 lowercase hex characters, nothing else.
    pub fn parse(text: &str) -> Option<Self> {
        if text == MAIN_ID {
            return Some(AccountId::Main);
        }
        let hex = text.len() == ID_BYTES * 2 && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        hex.then(|| AccountId::Extra(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        match self {
            AccountId::Main => MAIN_ID,
            AccountId::Extra(id) => id,
        }
    }

    fn generate() -> Self {
        AccountId::Extra(hex::encode(random_bytes::<ID_BYTES>()))
    }
}

/// An account as the UI sees it: no address, only the name chosen for it (if any), its number, when it was created,
/// whether it is the one this window has open, whether it is the one entered most recently and its network.
#[derive(Serialize, TS, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct AccountView {
    pub id: String,
    /// The name written by the user, already cleaned. `None`: the UI shows the automatic name with [`Self::auto_number`],
    /// in the language of the moment.
    pub name: Option<String>,
    /// The place in the list: account 1 is the profile folder, the rest by creation order.
    pub number: u32,
    /// The number of the automatic name ("Perfil 4"): the one fixed for this account, or else [`Self::number`].
    pub auto_number: u32,
    /// Creation time in Unix seconds (the account folder's), if the file system knows it.
    #[ts(type = "number | null")]
    pub created_at: Option<i64>,
    /// The account this window has open.
    pub current: bool,
    /// The account entered most recently, unlocked or created or restored (marked "Usado recientemente"). Choosing or
    /// opening an account does not move it. At most one account has it (`last-entered-account`).
    pub recent: bool,
    /// The network it works on (`account-network`; missing: the local one). `None`: that file cannot be read, so the
    /// account does not open.
    pub network: Option<Network>,
}

/// The accounts of a profile folder and the one open now.
#[derive(Debug, Clone)]
pub struct Accounts {
    root: PathBuf,
    current: AccountId,
}

impl Accounts {
    /// At startup, and each time another account opens in the same window: the account named in `current-account`
    /// (account 1 if that fails), after removing abandoned folders of other accounts that hold nothing but their lock
    /// file.
    pub fn at_startup(root: PathBuf) -> Self {
        let current = read_current(&root);
        remove_abandoned(&root, &current);
        let accounts = Accounts { root, current };
        accounts.fix_missing_numbers();
        accounts
    }

    /// Writes `account-number` for the accounts that have no automatic number fixed yet (created before that file
    /// existed, or whose naming failed), with their place in the list now, so removing an earlier account later does
    /// not change it. Account 1 is always 1 and is left alone. Best effort: errors are ignored.
    fn fix_missing_numbers(&self) {
        let Ok(list) = self.list() else { return };
        for view in list {
            let Some(id) = AccountId::parse(&view.id).filter(|id| *id != AccountId::Main) else { continue };
            let dir = self.dir(&id);
            let fixed = read_number(&dir).is_some() || read_name(&dir).as_deref().and_then(auto_number_in).is_some();
            if !fixed {
                let _ = write_small_file(&dir, NUMBER_FILE, view.auto_number.to_string().as_bytes());
            }
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn current(&self) -> &AccountId {
        &self.current
    }

    /// The account `current-account` names now (account 1 if it cannot be read), as [`Accounts::at_startup`] reads it:
    /// after [`Accounts::choose`] or a deletion, the one about to open.
    pub fn chosen(&self) -> AccountId {
        read_current(&self.root)
    }

    /// The folder of an account (never taken from the UI: ids are validated by [`AccountId::parse`]).
    pub fn dir(&self, id: &AccountId) -> PathBuf {
        match id {
            AccountId::Main => self.root.clone(),
            AccountId::Extra(id) => self.root.join(ACCOUNTS_DIR).join(id),
        }
    }

    pub fn current_dir(&self) -> PathBuf {
        self.dir(&self.current)
    }

    /// The saved name of the open account, if it has one.
    pub fn current_name(&self) -> Option<String> {
        read_name(&self.current_dir())
    }

    pub fn has_seed(&self, id: &AccountId) -> bool {
        has_seed(&self.dir(id))
    }

    /// The accounts with a seed: account 1 first, then the others by creation time.
    pub fn list(&self) -> io::Result<Vec<AccountView>> {
        let mut extras: Vec<(Option<i64>, String)> = Vec::new();
        for (id, dir) in extra_dirs(&self.root)? {
            if has_seed(&dir) {
                extras.push((created_at(&dir), id));
            }
        }
        // Unknown creation times go last; equal ones by id, so the order never changes between calls.
        extras.sort_by(|a, b| (a.0.is_none(), a.0, &a.1).cmp(&(b.0.is_none(), b.0, &b.1)));
        let recent = self.last_entered();
        let mut list = Vec::with_capacity(extras.len() + 1);
        if has_seed(&self.root) {
            list.push(self.view(AccountId::Main, 1, created_at(&self.root), recent.as_ref()));
        }
        for (number, (created, id)) in (2u32..).zip(extras) {
            list.push(self.view(AccountId::Extra(id), number, created, recent.as_ref()));
        }
        Ok(list)
    }

    fn view(&self, id: AccountId, number: u32, created_at: Option<i64>, recent: Option<&AccountId>) -> AccountView {
        let current = id == self.current;
        let recent = recent == Some(&id);
        let dir = self.dir(&id);
        let fixed = || read_number(&dir).unwrap_or(number);
        let (name, auto_number) = match read_name(&dir) {
            Some(name) => match auto_number_in(&name) {
                Some(n) => (None, n),
                None => (Some(name), fixed()),
            },
            None => (None, fixed()),
        };
        let network = read_network(&dir);
        AccountView { id: id.as_str().to_owned(), name, number, auto_number, created_at, current, recent, network }
    }

    /// The network account `id` works on (see [`read_network`]).
    pub fn network(&self, id: &AccountId) -> Option<Network> {
        read_network(&self.dir(id))
    }

    /// "Nuevo perfil" (or the network step of a first run) on `network`, before closing the open account: what to open
    /// next. With a seed, a new account is prepared (and opens next). Still empty, the open account itself is the one
    /// used: on the same network it stays open (its network is saved if it was only the first-run default), on another
    /// one its network is changed and it must open again. `open_on`: the network the open account opened on
    /// (`crate::opening_network`), which for account 1 of a first run may differ from what [`read_network`] assumes.
    pub fn prepare_new(&self, network: Network, open_on: Option<Network>) -> io::Result<NewAccount> {
        let current = self.current.clone();
        if self.has_seed(&current) {
            return Ok(NewAccount::Created(self.create(network)?));
        }
        if open_on == Some(network) {
            // On it only by default (account 1 of a first run): the choice is saved, so it is never asked again.
            pin_network(&self.dir(&current), network)?;
            return Ok(NewAccount::AlreadyOpen);
        }
        self.set_network(&current, network)?;
        Ok(NewAccount::Changed)
    }

    /// Changes the network of an account that has no seed yet: the open account is still empty when "Nuevo perfil"
    /// is chosen, so it is the one used, on the network chosen there. With a seed: `AlreadyExists`, nothing changes.
    pub fn set_network(&self, id: &AccountId, network: Network) -> io::Result<()> {
        if self.has_seed(id) {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        write_small_file(&self.dir(id), NETWORK_FILE, network.id().as_bytes())
    }

    /// Whether a cold start shows the profile list first: some account has a seed, so there is one to choose (even a
    /// single one). With none (a first run, or only an empty account 1) the front screen offers to create or restore
    /// straight away. A list that cannot be read opens the account as before.
    pub fn list_first_at_startup(&self) -> bool {
        self.list().is_ok_and(|list| !list.is_empty())
    }

    /// The account entered most recently, as `last-entered-account` names it. Missing: the open account (installations
    /// from before that file, or nothing entered yet). Present but malformed: none.
    fn last_entered(&self) -> Option<AccountId> {
        let path = self.root.join(LAST_ENTERED_FILE);
        if path.symlink_metadata().is_err() {
            return Some(self.current.clone());
        }
        AccountId::parse(read_small_file(&path)?.trim())
    }

    /// Remembers `id` as the account entered most recently: its session just opened (unlocked, or created or restored).
    /// Only a listed account (one with a seed).
    pub fn mark_entered(&self, id: &AccountId) -> io::Result<()> {
        if !self.has_seed(id) {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        write_small_file(&self.root, LAST_ENTERED_FILE, id.as_str().as_bytes())
    }

    /// Names an account that already has a seed (so a folder abandoned before that keeps holding only its lock) and
    /// returns it as listed now. Its automatic number is fixed first (`account-number`). An empty name (after
    /// [`clean_name`]) removes `account-name`: the automatic name applies again, with that same number. A name that
    /// is the automatic one ("Perfil 7" or "Profile 7") is saved as the automatic name with that number. Too long:
    /// `InvalidInput`, and nothing changes.
    pub fn set_name(&self, id: &AccountId, name: &str) -> io::Result<AccountView> {
        if !self.has_seed(id) {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        let clean = clean_name(name)?;
        let view = self.list()?.into_iter().find(|a| a.id == id.as_str()).ok_or(io::ErrorKind::NotFound)?;
        let typed_number = clean.as_deref().and_then(auto_number_in);
        let custom = clean.filter(|_| typed_number.is_none());
        let auto_number = typed_number.unwrap_or(view.auto_number);
        let dir = self.dir(id);
        write_small_file(&dir, NUMBER_FILE, auto_number.to_string().as_bytes())?;
        match &custom {
            Some(name) => write_small_file(&dir, NAME_FILE, name.as_bytes())?,
            None => match fs::remove_file(dir.join(NAME_FILE)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            },
        }
        Ok(AccountView { name: custom, auto_number, ..view })
    }

    /// Makes `id` the account to open next. Only a listed account (one with a seed) can be chosen.
    pub fn choose(&self, id: &AccountId) -> io::Result<()> {
        if !self.list()?.iter().any(|a| a.id == id.as_str()) {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        write_small_file(&self.root, CURRENT_FILE, id.as_str().as_bytes())
    }

    /// Prepares a private folder for a new account on `network`, empty but for that choice, and makes it the one to
    /// open next.
    pub fn create(&self, network: Network) -> io::Result<AccountId> {
        let id = AccountId::generate();
        let dir = self.dir(&id);
        if dir.symlink_metadata().is_ok() {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        fsutil::ensure_private_dir(&dir)?;
        write_small_file(&dir, NETWORK_FILE, network.id().as_bytes())?;
        write_small_file(&self.root, CURRENT_FILE, id.as_str().as_bytes())?;
        Ok(id)
    }

    // ---------- Deleting an account ----------

    /// First step of deleting `id`: checks it is a listed account in a real folder and holds its lock until
    /// [`Self::delete`]. `lock_held`: this process already holds it (its open account). Another window holding it:
    /// `InUse`, and nothing is touched.
    pub fn prepare_delete(&self, id: &AccountId, lock_held: bool) -> Result<Deletion, DeleteError> {
        let dir = self.dir(id);
        if let AccountId::Extra(_) = id {
            // Neither `accounts/` nor the account's folder may be a link (or a junction): what is removed must be
            // inside the profile folder.
            if !is_real_dir(&self.root.join(ACCOUNTS_DIR)) || !is_real_dir(&dir) {
                return Err(DeleteError::NotFound);
            }
        }
        if !has_seed(&dir) {
            return Err(DeleteError::NotFound);
        }
        let lock = if lock_held {
            None
        } else {
            Some(ProfileLock::acquire(&dir).map_err(|e| match e {
                LockError::InUse => DeleteError::InUse,
                LockError::Io(e) => DeleteError::Io(e),
            })?)
        };
        Ok(Deletion { id: id.clone(), dir, _lock: lock })
    }

    /// Removes the account's files (see the module docs), the databases and then the seed last but one, and then its
    /// failed attempts. Account 1 keeps its `instance.lock` in the profile folder. Another account's folder is removed
    /// too. If this process still holds its lock (its open account, until the next one opens) and the system refuses to
    /// remove an open file (Windows), the folder stays with that file only and is removed as abandoned when the
    /// accounts are read again. If `current-account` named it, account 1 opens next.
    pub fn delete(&self, deletion: Deletion) -> io::Result<()> {
        let Deletion { id, dir, _lock: lock } = deletion;
        let main = id == AccountId::Main;
        // Checked again: the password check took seconds, and meanwhile a folder could have been swapped for a link.
        if !main && (!is_real_dir(&self.root.join(ACCOUNTS_DIR)) || !is_real_dir(&dir)) {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        let (mut failed, mut databases) = (None, Vec::new());
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                // Not ours under account 1; under another account, removed like the rest.
                if !main && let Err(e) = remove_entry(&entry.path()) {
                    failed.get_or_insert(e);
                }
                continue;
            };
            // Its network goes with the seed: an account left with its seed after a failure opens on its own network.
            let keep_for_now = [SEED_FILE_NAME, ATTEMPTS_FILE_NAME, NETWORK_FILE, LOCK_FILE_NAME].contains(&name);
            if keep_for_now || (main && !main_owned(name)) {
                continue;
            }
            let networks = name == NETWORKS_DIR && is_real_dir(&entry.path());
            let removed =
                if networks { remove_but_databases(&entry.path(), &mut databases) } else { remove_entry(&entry.path()) };
            if let Err(e) = removed {
                failed.get_or_insert(e);
            }
        }
        // Something stayed: the databases and the seed too, so the account is still there as it was and the deletion
        // can be repeated.
        if let Some(e) = failed {
            return Err(e);
        }
        databases.iter().try_for_each(|path| remove_file_if_present(path))?;
        remove_file_if_present(&dir.join(SEED_FILE_NAME))?;
        // Only empty folders by now.
        let networks = dir.join(NETWORKS_DIR);
        if is_real_dir(&networks) && remove_entry(&networks).is_err() {
            log::warn!("[accounts] the empty folders of a deleted account could not be removed");
        }
        keys::forget_attempts(&dir);
        if self.current_file_names(&id) {
            let _ = fs::remove_file(self.root.join(CURRENT_FILE));
        }
        if self.last_entered_file_names(&id) {
            // Emptied, not removed: missing would mark the open account again, as before the file existed.
            let _ = write_small_file(&self.root, LAST_ENTERED_FILE, b"");
        }
        // Without the seed it is no longer listed; its network goes now. Not ignored: left behind under account 1, an
        // account created there later would start on that network instead of the local one, so the failure is
        // reported (and "Nuevo perfil" can still choose the network of that empty account 1).
        remove_file_if_present(&dir.join(NETWORK_FILE))?;
        if main {
            return Ok(());
        }
        // Without the seed the account is no longer listed: what follows is tidying up.
        drop(lock);
        let _ = fs::remove_file(dir.join(LOCK_FILE_NAME));
        let _ = fs::remove_dir(&dir);
        log::info!("[accounts] deleted an account");
        Ok(())
    }

    /// After deleting the open account: the account to open next. The first listed one that no other window
    /// has open (or, if all are, the first one), and the profile list is shown first. With none left, account 1 (no
    /// seed: the welcome screen). Returns whether any account is left.
    pub fn choose_after_delete(&self) -> io::Result<bool> {
        let list = self.list()?;
        let free = list.iter().find(|a| {
            AccountId::parse(&a.id).is_some_and(|id| ProfileLock::acquire(&self.dir(&id)).is_ok())
        });
        let Some(next) = free.or(list.first()) else {
            write_small_file(&self.root, CURRENT_FILE, MAIN_ID.as_bytes())?;
            return Ok(false);
        };
        write_small_file(&self.root, CURRENT_FILE, next.id.as_bytes())?;
        write_small_file(&self.root, SHOW_ACCOUNTS_FILE, b"1")?;
        Ok(true)
    }

    /// Whether `current-account` names `id`.
    fn current_file_names(&self, id: &AccountId) -> bool {
        read_small_file(&self.root.join(CURRENT_FILE)).is_some_and(|text| text.trim() == id.as_str())
    }

    /// Whether `last-entered-account` names `id`.
    fn last_entered_file_names(&self, id: &AccountId) -> bool {
        read_small_file(&self.root.join(LAST_ENTERED_FILE)).is_some_and(|text| text.trim() == id.as_str())
    }
}

/// What "Nuevo perfil" prepared ([`Accounts::prepare_new`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewAccount {
    /// A new, empty account on the chosen network: it opens next.
    Created(AccountId),
    /// The open account is still empty and already on that network: nothing changes.
    AlreadyOpen,
    /// The open account is still empty and is now on the chosen network: it must open again.
    Changed,
}

/// An account being deleted: its folder checked and its lock held (see [`Accounts::prepare_delete`]).
#[derive(Debug)]
pub struct Deletion {
    id: AccountId,
    dir: PathBuf,
    _lock: Option<ProfileLock>,
}

impl Deletion {
    /// The account's folder (for checking its password).
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

/// Why an account cannot be deleted.
#[derive(Debug)]
pub enum DeleteError {
    /// Another window has it open.
    InUse,
    /// Not a listed account, or its folder is not a real folder inside the profile folder.
    NotFound,
    /// The password check failed (wrong password, a wait pending...).
    Key(KeyError),
    Io(io::Error),
}

/// Whether `path` is a folder itself, not a link or a junction to one.
fn is_real_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.file_type().is_dir())
}

/// Whether `name`, in the profile folder, belongs to account 1: [`MAIN_OWNED`] and the temp files of its files.
fn main_owned(name: &str) -> bool {
    MAIN_OWNED.contains(&name)
        || ([SEED_FILE_NAME, ATTEMPTS_FILE_NAME, NAME_FILE, NUMBER_FILE, NETWORK_FILE]
            .iter()
            .any(|base| name.starts_with(&format!("{base}.")))
            && name.ends_with(".tmp"))
}

/// Removes a file, a folder with its contents or a link, never following links (`remove_dir_all` removes a link
/// itself, not what it points to). A link to a folder on Windows (or a junction) is removed with `remove_dir`.
fn remove_entry(path: &Path) -> io::Result<()> {
    let kind = path.symlink_metadata()?.file_type();
    if kind.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path).or_else(|e| if kind.is_symlink() { fs::remove_dir(path) } else { Err(e) })
    }
}

/// Removes what is under the folder `dir` ([`NETWORKS_DIR`] of an account), links as links, except the databases, with
/// the files SQLite keeps beside them: added to `databases` in the order they are to be removed, each one after its own.
fn remove_but_databases(dir: &Path, databases: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut failed = None;
    let mut database = None;
    for entry in fs::read_dir(dir)? {
        let (path, name) = entry.map(|e| (e.path(), e.file_name()))?;
        let name = name.to_string_lossy();
        let removed = if is_real_dir(&path) {
            remove_but_databases(&path, databases)
        } else if name == DATABASE_FILE {
            database = Some(path);
            Ok(())
        } else if name.starts_with(&format!("{DATABASE_FILE}-")) {
            databases.push(path);
            Ok(())
        } else {
            remove_entry(&path)
        };
        if let Err(e) = removed {
            failed.get_or_insert(e);
        }
    }
    databases.extend(database);
    failed.map_or(Ok(()), Err)
}

fn remove_file_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Whether the previous run asked to show the profile list first (see [`SHOW_ACCOUNTS_FILE`]). The file is removed: it
/// only applies once.
pub fn take_show_accounts(root: &Path) -> bool {
    let path = root.join(SHOW_ACCOUNTS_FILE);
    let found = path.symlink_metadata().is_ok_and(|m| m.is_file());
    let _ = fs::remove_file(&path);
    found
}

/// Characters that show nothing or reorder the text around them (zero-width ones, direction marks and overrides, the
/// soft hyphen, the byte order mark): a name could otherwise look like another one or be invisible.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
    )
}

/// A name as it is stored and shown: invisible characters removed, control characters and any run of spaces, tabs or
/// line breaks turned into a single space, and the ends trimmed. `None` if nothing is left (the default name applies).
/// More than [`MAX_NAME_CHARS`] characters: `InvalidInput` (never cut silently).
pub fn clean_name(text: &str) -> io::Result<Option<String>> {
    let too_long = || io::Error::from(io::ErrorKind::InvalidInput);
    if text.len() > MAX_NAME_INPUT_BYTES {
        return Err(too_long());
    }
    let spaced: String =
        text.chars().filter(|&c| !is_invisible(c)).map(|c| if c.is_control() { ' ' } else { c }).collect();
    let name = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(too_long());
    }
    Ok((!name.is_empty()).then_some(name))
}

/// The name saved in an account's folder, cleaned again (the file may have been edited by hand). Missing, not a plain
/// file, not UTF-8, too long or empty: `None`.
fn read_name(dir: &Path) -> Option<String> {
    let path = dir.join(NAME_FILE);
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return None;
    }
    clean_name(&read_small_file(&path)?).ok().flatten()
}

/// A positive number written plainly: digits only, no sign and no leading zero.
fn parse_number(digits: &str) -> Option<u32> {
    let plain = !digits.starts_with('0') && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    plain.then(|| digits.parse().ok()).flatten()
}

/// The number in an automatic name exactly as the UI wrote it before `account-number` existed, in either language:
/// "Perfil 4" or "Profile 4" (a cleaned name). Anything else (other case, extra words, "Perfil 04"): `None`.
fn auto_number_in(name: &str) -> Option<u32> {
    parse_number(name.strip_prefix("Perfil ").or_else(|| name.strip_prefix("Profile "))?)
}

/// The number fixed for an account's automatic name. Missing, not a plain file or not a plain number: `None`.
fn read_number(dir: &Path) -> Option<u32> {
    let path = dir.join(NUMBER_FILE);
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return None;
    }
    parse_number(read_small_file(&path)?.trim())
}

fn has_seed(dir: &Path) -> bool {
    dir.join(SEED_FILE_NAME).symlink_metadata().is_ok_and(|m| m.is_file())
}

/// The folders under `accounts/` with a valid id (anything else there is ignored, links included).
fn extra_dirs(root: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let entries = match fs::read_dir(root.join(ACCOUNTS_DIR)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        if AccountId::parse(&name).is_some_and(|id| id != AccountId::Main)
            && entry.file_type().is_ok_and(|t| t.is_dir())
        {
            found.push((name, entry.path()));
        }
    }
    Ok(found)
}

/// The folder's creation time (or, where the file system does not keep it, the seed's last change).
fn created_at(dir: &Path) -> Option<i64> {
    let time = fs::metadata(dir)
        .and_then(|m| m.created())
        .or_else(|_| fs::metadata(dir.join(SEED_FILE_NAME)).and_then(|m| m.modified()))
        .ok()?;
    i64::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()
}

/// The account to open: the one in `current-account` if it is valid and its folder exists, otherwise account 1.
fn read_current(root: &Path) -> AccountId {
    let Some(text) = read_small_file(&root.join(CURRENT_FILE)) else { return AccountId::Main };
    match AccountId::parse(text.trim()) {
        Some(AccountId::Extra(id)) => {
            let exists = root.join(ACCOUNTS_DIR).join(&id).symlink_metadata().is_ok_and(|m| m.is_dir());
            if exists { AccountId::Extra(id) } else { AccountId::Main }
        }
        _ => AccountId::Main,
    }
}

/// Removes folders of other accounts that hold nothing but `instance.lock` and the network chosen for them (a new
/// account that was abandoned before creating or restoring it). One that another window has open is left alone. Best
/// effort: errors are ignored.
fn remove_abandoned(root: &Path, current: &AccountId) {
    let Ok(dirs) = extra_dirs(root) else { return };
    for (id, dir) in dirs {
        if AccountId::Extra(id) == *current || !only_new_account_files(&dir) {
            continue;
        }
        let lock = match ProfileLock::acquire(&dir) {
            Ok(lock) => lock,
            Err(_) => continue,
        };
        let _ = fs::remove_file(dir.join(NETWORK_FILE));
        drop(lock);
        let _ = fs::remove_file(dir.join(LOCK_FILE_NAME));
        // Fails, and keeps the folder, if anything appeared in it meanwhile.
        if fs::remove_dir(&dir).is_ok() {
            log::info!("[accounts] removed an abandoned empty account folder");
        }
    }
}

/// Whether the folder holds nothing but what a new account has before its seed: its lock and its network.
fn only_new_account_files(dir: &Path) -> bool {
    let Ok(mut entries) = fs::read_dir(dir) else { return false };
    entries.all(|e| e.is_ok_and(|e| e.file_name() == LOCK_FILE_NAME || e.file_name() == NETWORK_FILE))
}

/// The network an account works on: `account-network` in its folder. Missing, with a seed: an account created before
/// that file existed, always local ([`network::LEGACY`](crate::network::LEGACY)). Missing, without a seed: account 1
/// of a first run ([`network::FIRST_RUN`](crate::network::FIRST_RUN)). An unknown id, a file that is not plain or
/// cannot be read: `None`, never a guess.
pub fn read_network(dir: &Path) -> Option<Network> {
    network_in(dir, crate::network::FIRST_RUN)
}

/// [`read_network`] with the first-run network given, so a test can prove that changing it moves no old account.
fn network_in(dir: &Path, first_run: Network) -> Option<Network> {
    let path = dir.join(NETWORK_FILE);
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Some(if has_seed(dir) { crate::network::LEGACY } else { first_run });
        }
        Ok(m) if m.is_file() => {}
        _ => return None,
    }
    Network::from_id(read_small_file(&path)?.trim())
}

/// Whether the account in `dir` has its network settled: it has a seed (with or without `account-network`, see
/// [`read_network`]) or `account-network` is there (chosen on "Nuevo perfil" or on the network step). Not settled:
/// account 1 of a first run, where creating or restoring starts by asking the network.
pub fn network_chosen(dir: &Path) -> bool {
    has_seed(dir) || dir.join(NETWORK_FILE).symlink_metadata().is_ok()
}

/// Pins the network of the account in `dir` just before its seed is written (creating or restoring), so the account
/// never depends on what [`read_network`] assumes for a missing file. Writes `account-network` (the network's id, as
/// everywhere else) only when the folder has neither a seed nor that file: a network already there (chosen on "Nuevo
/// perfil", or anything else, even damaged) is never touched, and an account that already has a seed keeps reading as
/// it always did (no file: the local network). Private to the user like the other small files, and created
/// exclusively: temp file, fsync, then `hard_link`, which fails rather than replace a file that appeared meanwhile.
/// The seed written next syncs the folder, which keeps this entry too. `Ok(true)`: this call wrote it, so a seed
/// that then fails to be written can take it back ([`unpin_network`]).
pub fn pin_network(dir: &Path, network: Network) -> io::Result<bool> {
    fsutil::ensure_private_dir(dir)?;
    let path = dir.join(NETWORK_FILE);
    if has_seed(dir) || path.symlink_metadata().is_ok() {
        return Ok(false);
    }
    let temporary = dir.join(format!("{NETWORK_FILE}.{}.tmp", hex::encode(random_bytes::<8>())));
    let linked = write_new_private(&temporary, network.id().as_bytes()).and_then(|()| fs::hard_link(&temporary, &path));
    let _ = fs::remove_file(&temporary);
    match linked {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// Takes back a network that [`pin_network`] just wrote, when the seed then could not be written: a failed attempt
/// leaves the folder as it was. Never once a seed is there: a seed is never left without its network. Best effort.
pub fn unpin_network(dir: &Path) {
    if !has_seed(dir) {
        let _ = fs::remove_file(dir.join(NETWORK_FILE));
    }
}

fn read_small_file(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut text = String::new();
    file.take(MAX_SMALL_FILE).read_to_string(&mut text).ok()?;
    Some(text)
}

/// Replaces `dir/name` whole (temp file, fsync and `rename`), private to the user.
fn write_small_file(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let temporary = dir.join(format!("{name}.{}.tmp", hex::encode(random_bytes::<8>())));
    let result = write_new_private(&temporary, bytes).and_then(|()| fs::rename(&temporary, dir.join(name)));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Creates `path` (it must not exist), private to the user, with `bytes`, synced.
fn write_new_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(dir: &Path) {
        fsutil::ensure_private_dir(dir).unwrap();
        fs::write(dir.join(SEED_FILE_NAME), b"seed").unwrap();
    }

    fn ids(accounts: &Accounts) -> Vec<String> {
        accounts.list().unwrap().into_iter().map(|a| a.id).collect()
    }

    #[test]
    fn the_existing_profile_is_account_1_without_moving_anything() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        assert_eq!(accounts.current(), &AccountId::Main);
        assert_eq!(accounts.current_dir(), dir.path());
        let list = accounts.list().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!((list[0].id.as_str(), list[0].number, list[0].current), (MAIN_ID, 1, true));
        assert!(list[0].created_at.is_some());
        // Nothing was created or moved: the seed stays where it was and there is no `accounts/` or `current-account`.
        let names: Vec<_> = fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, [SEED_FILE_NAME]);
    }

    #[test]
    fn folders_without_a_seed_are_not_listed() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path());
        let with_seed = "a".repeat(32);
        let without = "b".repeat(32);
        seed(&dir.path().join(ACCOUNTS_DIR).join(&with_seed));
        let empty = dir.path().join(ACCOUNTS_DIR).join(&without);
        fsutil::ensure_private_dir(&empty).unwrap();
        fs::write(empty.join("something"), b"x").unwrap();
        // Badly named entries are ignored too.
        fsutil::ensure_private_dir(&dir.path().join(ACCOUNTS_DIR).join("not-an-id")).unwrap();
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        assert_eq!(ids(&accounts), [MAIN_ID.to_owned(), with_seed]);
        let numbers: Vec<u32> = accounts.list().unwrap().iter().map(|a| a.number).collect();
        assert_eq!(numbers, [1, 2]);
    }

    #[test]
    fn a_broken_current_account_file_opens_account_1() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path());
        let missing = "c".repeat(32);
        for text in ["", "rubbish", "../../etc", "ABCDEF", missing.as_str(), "main\n"] {
            fs::write(dir.path().join(CURRENT_FILE), text).unwrap();
            let accounts = Accounts::at_startup(dir.path().to_path_buf());
            assert_eq!(accounts.current(), &AccountId::Main, "{text:?}");
        }
        // A directory in its place, too.
        fs::remove_file(dir.path().join(CURRENT_FILE)).unwrap();
        fs::create_dir(dir.path().join(CURRENT_FILE)).unwrap();
        assert_eq!(Accounts::at_startup(dir.path().to_path_buf()).current(), &AccountId::Main);
    }

    #[test]
    fn a_valid_current_account_file_opens_that_account() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path());
        let id = "0123456789abcdef0123456789abcdef";
        seed(&dir.path().join(ACCOUNTS_DIR).join(id));
        fs::write(dir.path().join(CURRENT_FILE), format!("{id}\n")).unwrap();
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        assert_eq!(accounts.current(), &AccountId::Extra(id.to_owned()));
        assert_eq!(accounts.current_dir(), dir.path().join(ACCOUNTS_DIR).join(id));
        let current: Vec<bool> = accounts.list().unwrap().iter().map(|a| a.current).collect();
        assert_eq!(current, [false, true]);
    }

    #[test]
    fn ids_that_could_be_paths_are_rejected() {
        for bad in [
            "..",
            "../x",
            "/etc",
            "a/b",
            "a\\b",
            "..\\..",
            "",
            "MAIN",
            "0123456789ABCDEF0123456789ABCDEF",
            "0123456789abcdef0123456789abcde",
            "0123456789abcdef0123456789abcdef0",
            "0123456789abcdef/123456789abcdef",
            "0123456789abcdef.123456789abcdef",
            "0123456789abcdef\\123456789abcdef",
            "0123456789abcdeg0123456789abcdef",
        ] {
            assert_eq!(AccountId::parse(bad), None, "{bad:?}");
        }
        assert_eq!(AccountId::parse("main"), Some(AccountId::Main));
        let good = "0123456789abcdef0123456789abcdef";
        assert_eq!(AccountId::parse(good), Some(AccountId::Extra(good.to_owned())));
    }

    #[test]
    fn only_listed_accounts_can_be_chosen() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let unknown = AccountId::Extra("d".repeat(32));
        assert_eq!(accounts.choose(&unknown).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(!dir.path().join(CURRENT_FILE).exists());
        accounts.choose(&AccountId::Main).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join(CURRENT_FILE)).unwrap(), MAIN_ID);
    }

    #[test]
    fn a_new_account_gets_a_private_folder_and_opens_next() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let id = accounts.create(Network::Undeployed).unwrap();
        assert!(matches!(&id, AccountId::Extra(hex) if AccountId::parse(hex) == Some(id.clone())));
        let folder = accounts.dir(&id);
        assert!(folder.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&folder).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(fs::metadata(dir.path().join(CURRENT_FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Not listed until it has a seed, but it is the one opened next.
        assert_eq!(ids(&accounts), [MAIN_ID]);
        assert_eq!(Accounts::at_startup(dir.path().to_path_buf()).current(), &id);
        // No temp files left behind.
        let leftovers = fs::read_dir(dir.path()).unwrap().filter(|e| {
            e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".tmp")
        });
        assert_eq!(leftovers.count(), 0);
    }

    #[test]
    fn an_abandoned_new_account_is_removed_at_the_next_startup_unless_open() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let id = accounts.create(Network::Undeployed).unwrap();
        let folder = accounts.dir(&id);
        // Opened (lock taken) and then abandoned: back to account 1.
        let lock = ProfileLock::acquire(&folder).unwrap();
        accounts.choose(&AccountId::Main).unwrap();
        // While another window holds it, it stays.
        Accounts::at_startup(dir.path().to_path_buf());
        assert!(folder.is_dir());
        drop(lock);
        // It is still the current one: kept.
        write_small_file(dir.path(), CURRENT_FILE, id.as_str().as_bytes()).unwrap();
        Accounts::at_startup(dir.path().to_path_buf());
        assert!(folder.is_dir());
        // Not current, holding only its lock file: removed.
        accounts.choose(&AccountId::Main).unwrap();
        Accounts::at_startup(dir.path().to_path_buf());
        assert!(!folder.exists());
    }

    #[test]
    fn an_abandoned_folder_with_anything_else_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path());
        let folder = dir.path().join(ACCOUNTS_DIR).join("e".repeat(32));
        drop(ProfileLock::acquire(&folder).unwrap());
        fs::write(folder.join("attempts.v1"), b"x").unwrap();
        Accounts::at_startup(dir.path().to_path_buf());
        assert!(folder.join(LOCK_FILE_NAME).exists());
    }

    #[test]
    fn accounts_are_numbered_by_creation_order() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let mut created = Vec::new();
        for _ in 0..3 {
            let id = accounts.create(Network::Undeployed).unwrap();
            seed(&accounts.dir(&id));
            created.push(id.as_str().to_owned());
            // Creation times in whole seconds: the order must not hang on the id when they differ.
            std::thread::sleep(std::time::Duration::from_millis(1100));
        }
        let list = Accounts::at_startup(dir.path().to_path_buf()).list().unwrap();
        let order: Vec<&str> = list.iter().skip(1).map(|a| a.id.as_str()).collect();
        assert_eq!(order, created.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(list.iter().map(|a| a.number).collect::<Vec<_>>(), [1, 2, 3, 4]);
    }

    // ---------- Names ----------

    fn names(accounts: &Accounts) -> Vec<Option<String>> {
        accounts.list().unwrap().into_iter().map(|a| a.name).collect()
    }

    #[test]
    fn an_account_without_a_name_file_has_no_name() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path());
        seed(&dir.path().join(ACCOUNTS_DIR).join("a".repeat(32)));
        assert_eq!(names(&Accounts::at_startup(dir.path().to_path_buf())), [None, None]);
    }

    #[test]
    fn a_name_is_saved_in_the_account_folder_and_listed() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let id = accounts.create(Network::Undeployed).unwrap();
        seed(&accounts.dir(&id));
        assert_eq!(accounts.current_name(), None);
        accounts.set_name(&AccountId::Main, "  Trabajo  ").unwrap();
        assert_eq!(accounts.current_name().as_deref(), Some("Trabajo"));
        accounts.set_name(&id, "Personal ñ 😀").unwrap();
        assert_eq!(names(&accounts), [Some("Trabajo".to_owned()), Some("Personal ñ 😀".to_owned())]);
        // Account 1's file is in the profile folder, the other's in its own; nothing else (no temp files).
        assert_eq!(fs::read_to_string(dir.path().join(NAME_FILE)).unwrap(), "Trabajo");
        assert_eq!(fs::read_to_string(accounts.dir(&id).join(NAME_FILE)).unwrap(), "Personal ñ 😀");
        let mut files: Vec<_> = fs::read_dir(accounts.dir(&id)).unwrap().map(|e| e.unwrap().file_name()).collect();
        files.sort();
        assert_eq!(files, [NAME_FILE, NETWORK_FILE, NUMBER_FILE, SEED_FILE_NAME]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(dir.path().join(NAME_FILE)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Renamed, then emptied: back to the default name, and the file is gone.
        accounts.set_name(&id, "Otro").unwrap();
        assert_eq!(names(&accounts)[1].as_deref(), Some("Otro"));
        accounts.set_name(&id, " \t\n ").unwrap();
        assert_eq!(names(&accounts)[1], None);
        assert!(!accounts.dir(&id).join(NAME_FILE).exists());
        accounts.set_name(&id, "").unwrap();
    }

    #[test]
    fn an_account_without_a_seed_cannot_be_named() {
        let dir = tempfile::tempdir().unwrap();
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        assert_eq!(accounts.set_name(&AccountId::Main, "x").unwrap_err().kind(), io::ErrorKind::NotFound);
        seed(dir.path());
        let id = accounts.create(Network::Undeployed).unwrap();
        assert_eq!(accounts.set_name(&id, "x").unwrap_err().kind(), io::ErrorKind::NotFound);
        // So an abandoned new account still holds nothing but its lock and is removed.
        assert!(!accounts.dir(&id).join(NAME_FILE).exists());
    }

    #[test]
    fn names_are_cleaned_and_limited() {
        assert_eq!(clean_name("").unwrap(), None);
        assert_eq!(clean_name("   ").unwrap(), None);
        assert_eq!(clean_name("\u{200B}\u{FEFF}").unwrap(), None, "only invisible characters");
        assert_eq!(clean_name("  a   b  ").unwrap().as_deref(), Some("a b"));
        assert_eq!(clean_name("a\nb\r\nc\td\0e\u{7}f\u{85}g").unwrap().as_deref(), Some("a b c d e f g"));
        assert_eq!(clean_name("ad\u{202E}nimda\u{200F}").unwrap().as_deref(), Some("adnimda"), "no direction override");
        // Never a path, never markup: those characters are kept as text (the UI escapes them).
        assert_eq!(clean_name("../../etc/passwd").unwrap().as_deref(), Some("../../etc/passwd"));
        assert_eq!(clean_name("<b>x</b> & \"y\"").unwrap().as_deref(), Some("<b>x</b> & \"y\""));
        // 40 characters fit (counted as characters, not bytes); 41 do not, and nothing is cut.
        let forty = "ñ".repeat(MAX_NAME_CHARS);
        assert_eq!(clean_name(&forty).unwrap().as_deref(), Some(forty.as_str()));
        assert_eq!(clean_name(&format!("  {forty}  ")).unwrap().as_deref(), Some(forty.as_str()), "spaces do not count");
        let emoji = "😀".repeat(MAX_NAME_CHARS);
        assert_eq!(clean_name(&emoji).unwrap().as_deref(), Some(emoji.as_str()));
        for long in ["a".repeat(MAX_NAME_CHARS + 1), "x".repeat(10_000), format!("{} ", " ".repeat(2000))] {
            assert_eq!(clean_name(&long).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn a_too_long_name_is_refused_and_the_old_one_stays() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        accounts.set_name(&AccountId::Main, "Casa").unwrap();
        let error = accounts.set_name(&AccountId::Main, &"a".repeat(MAX_NAME_CHARS + 1)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(names(&accounts), [Some("Casa".to_owned())]);
    }

    #[test]
    fn a_damaged_name_file_shows_the_default_name() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let path = dir.path().join(NAME_FILE);
        for bytes in [&b""[..], b"  \n", b"\xff\xfe not utf-8", "a".repeat(200).as_bytes()] {
            fs::write(&path, bytes).unwrap();
            assert_eq!(names(&accounts), [None], "{bytes:?}");
        }
        // Edited by hand with control characters: cleaned on reading too.
        fs::write(&path, "Mi\r\nperfil\u{202E}\n").unwrap();
        assert_eq!(names(&accounts), [Some("Mi perfil".to_owned())]);
        // A folder in its place is not read.
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(names(&accounts), [None]);
    }

    // ---------- Automatic names ----------

    /// (name, auto_number) of each listed account.
    fn shown(accounts: &Accounts) -> Vec<(Option<String>, u32)> {
        accounts.list().unwrap().into_iter().map(|a| (a.name, a.auto_number)).collect()
    }

    /// Account 1 plus `n` more, created in order (distinct creation times are not needed: equal ones go by id).
    fn with_extras(dir: &Path, n: usize) -> (Accounts, Vec<AccountId>) {
        seed(dir);
        let mut ids = Vec::new();
        for i in 0..n {
            let id = AccountId::Extra(format!("{i:0>32}"));
            seed(&dir.join(ACCOUNTS_DIR).join(id.as_str()));
            ids.push(id);
        }
        (Accounts::at_startup(dir.to_path_buf()), ids)
    }

    #[test]
    fn left_empty_the_automatic_number_is_fixed_and_survives_removing_other_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let (accounts, ids) = with_extras(dir.path(), 2);
        let view = accounts.set_name(&ids[1], "").unwrap();
        assert_eq!((view.name, view.number, view.auto_number), (None, 3, 3));
        // Stored as a mark with the number, never as a text in some language.
        assert_eq!(fs::read_to_string(accounts.dir(&ids[1]).join(NUMBER_FILE)).unwrap(), "3");
        assert!(!accounts.dir(&ids[1]).join(NAME_FILE).exists());
        // Another account goes away: the place in the list changes, the automatic number does not.
        fs::remove_dir_all(accounts.dir(&ids[0])).unwrap();
        let list = accounts.list().unwrap();
        assert_eq!((list[1].number, list[1].auto_number, list[1].name.as_deref()), (2, 3, None));
    }

    #[test]
    fn without_any_file_the_automatic_number_is_the_place_in_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let (accounts, _) = with_extras(dir.path(), 1);
        assert_eq!(shown(&accounts), [(None, 1), (None, 2)]);
    }

    #[test]
    fn at_startup_an_account_without_a_fixed_number_gets_its_place_now() {
        let dir = tempfile::tempdir().unwrap();
        let (accounts, ids) = with_extras(dir.path(), 3);
        // Account 1 needs no file. Account 3 has an old automatic name: its number is already in it.
        assert!(!dir.path().join(NUMBER_FILE).exists());
        for id in &ids {
            fs::remove_file(accounts.dir(id).join(NUMBER_FILE)).unwrap();
        }
        fs::write(accounts.dir(&ids[1]).join(NAME_FILE), "Perfil 9").unwrap();
        fs::write(accounts.dir(&ids[2]).join(NAME_FILE), "Casa").unwrap();
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        assert!(!dir.path().join(NUMBER_FILE).exists());
        assert_eq!(fs::read_to_string(accounts.dir(&ids[0]).join(NUMBER_FILE)).unwrap(), "2");
        assert!(!accounts.dir(&ids[1]).join(NUMBER_FILE).exists());
        assert_eq!(fs::read_to_string(accounts.dir(&ids[2]).join(NUMBER_FILE)).unwrap(), "4");
        // An earlier account goes away: the numbers stay.
        fs::remove_dir_all(accounts.dir(&ids[0])).unwrap();
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        assert_eq!(shown(&accounts), [(None, 1), (None, 9), (Some("Casa".to_owned()), 4)]);
    }

    #[test]
    fn the_old_saved_automatic_name_is_read_as_automatic_in_both_languages() {
        let dir = tempfile::tempdir().unwrap();
        let (accounts, ids) = with_extras(dir.path(), 2);
        // Written by the previous version: the text in the language of that moment, with the number of then.
        fs::write(dir.path().join(NAME_FILE), "Perfil 1").unwrap();
        fs::write(accounts.dir(&ids[0]).join(NAME_FILE), "Profile 7").unwrap();
        fs::write(accounts.dir(&ids[1]).join(NAME_FILE), "Perfil 3\n").unwrap();
        assert_eq!(shown(&accounts), [(None, 1), (None, 7), (None, 3)]);
        // Only that exact shape: anything else is a name the user wrote and stays as it is.
        for custom in ["perfil 2", "Perfil", "Perfil 2b", "Perfil 02", "Perfil -2", "Perfil 0", "Mi Perfil 2", "Perfiles 2", "Perfil 99999999999"] {
            fs::write(dir.path().join(NAME_FILE), custom).unwrap();
            assert_eq!(shown(&accounts)[0], (Some(custom.to_owned()), 1), "{custom}");
        }
    }

    #[test]
    fn emptying_an_old_automatic_name_keeps_its_number() {
        let dir = tempfile::tempdir().unwrap();
        let (accounts, ids) = with_extras(dir.path(), 1);
        fs::write(accounts.dir(&ids[0]).join(NAME_FILE), "Perfil 5").unwrap();
        let view = accounts.set_name(&ids[0], "  ").unwrap();
        assert_eq!((view.name, view.auto_number), (None, 5));
        assert_eq!(fs::read_to_string(accounts.dir(&ids[0]).join(NUMBER_FILE)).unwrap(), "5");
        assert!(!accounts.dir(&ids[0]).join(NAME_FILE).exists(), "migrated: only the mark is left");
        assert_eq!(shown(&accounts)[1], (None, 5));
    }

    #[test]
    fn a_written_name_and_back_to_automatic_keeps_the_number() {
        let dir = tempfile::tempdir().unwrap();
        let (accounts, ids) = with_extras(dir.path(), 2);
        // Named when created (number 3 then), renamed later, then emptied once its place in the list changed.
        let view = accounts.set_name(&ids[1], "Trabajo").unwrap();
        assert_eq!((view.name.as_deref(), view.auto_number), (Some("Trabajo"), 3));
        assert_eq!(accounts.set_name(&ids[1], "Casa").unwrap().name.as_deref(), Some("Casa"));
        fs::remove_dir_all(accounts.dir(&ids[0])).unwrap();
        assert_eq!(accounts.list().unwrap()[1].number, 2, "now second in the list");
        let view = accounts.set_name(&ids[1], "").unwrap();
        assert_eq!((view.name, view.number, view.auto_number), (None, 2, 3));
    }

    #[test]
    fn typing_the_automatic_name_by_hand_makes_it_automatic() {
        let dir = tempfile::tempdir().unwrap();
        let (accounts, ids) = with_extras(dir.path(), 1);
        let view = accounts.set_name(&ids[0], "  Profile   4 ").unwrap();
        assert_eq!((view.name, view.auto_number), (None, 4));
        assert_eq!(shown(&accounts)[1], (None, 4));
        assert!(!accounts.dir(&ids[0]).join(NAME_FILE).exists());
    }

    #[test]
    fn a_damaged_number_file_falls_back_to_the_place_in_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let (accounts, ids) = with_extras(dir.path(), 1);
        let path = accounts.dir(&ids[0]).join(NUMBER_FILE);
        for bytes in [&b""[..], b"0", b"-3", b"03", b"3x", b"\xff", b"99999999999", "9".repeat(300).as_bytes()] {
            fs::write(&path, bytes).unwrap();
            assert_eq!(shown(&accounts)[1], (None, 2), "{bytes:?}");
        }
        fs::write(&path, "6\n").unwrap();
        assert_eq!(shown(&accounts)[1], (None, 6));
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(shown(&accounts)[1], (None, 2), "a folder in its place is not read");
    }

    #[test]
    fn a_refused_name_changes_neither_file() {
        let dir = tempfile::tempdir().unwrap();
        let (accounts, _) = with_extras(dir.path(), 0);
        let error = accounts.set_name(&AccountId::Main, &"a".repeat(MAX_NAME_CHARS + 1)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(!dir.path().join(NUMBER_FILE).exists());
        assert!(!dir.path().join(NAME_FILE).exists());
        // Cleaned as before saving: invisible characters out, spaces joined.
        let view = accounts.set_name(&AccountId::Main, "\u{200B} Mi \t perfil\u{202E} ").unwrap();
        assert_eq!(view.name.as_deref(), Some("Mi perfil"));
    }

    // ---------- Deleting ----------

    const PASSWORD: &str = "una contraseña";

    /// An account with a real seed (fast Argon2id), some mail data and a name.
    fn real_account(dir: &Path) {
        fsutil::ensure_private_dir(dir).unwrap();
        keys::create_with(dir, PASSWORD, &keys::TEST_POLICY).unwrap();
        let scope = dir.join(NETWORKS_DIR).join("undeployed").join("abc");
        fs::create_dir_all(scope.join("wallet")).unwrap();
        fs::write(scope.join("mail.db"), b"db").unwrap();
        fs::write(scope.join("wallet").join("state"), b"w").unwrap();
        fs::write(dir.join(NAME_FILE), b"Trabajo").unwrap();
    }

    /// What the command does for an account that is not open: lock, password, removal.
    fn delete_with(accounts: &Accounts, id: &AccountId, password: &str, lock_held: bool) -> Result<(), DeleteError> {
        let deletion = accounts.prepare_delete(id, lock_held)?;
        keys::check_password_with(deletion.dir(), password, &keys::TEST_POLICY).map_err(DeleteError::Key)?;
        accounts.delete(deletion).map_err(DeleteError::Io)
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn an_account_is_deleted_with_its_password_and_the_others_stay() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        let (one, two) = (AccountId::Extra("a".repeat(32)), AccountId::Extra("b".repeat(32)));
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        real_account(&accounts.dir(&one));
        real_account(&accounts.dir(&two));
        delete_with(&accounts, &one, PASSWORD, false).unwrap();
        assert!(!accounts.dir(&one).exists(), "its whole folder is gone");
        assert_eq!(ids(&accounts), [MAIN_ID.to_owned(), "b".repeat(32)]);
        // The others keep everything, and still open with their password.
        assert!(accounts.dir(&two).join(NETWORKS_DIR).join("undeployed/abc/mail.db").is_file());
        assert!(dir.path().join(NETWORKS_DIR).join("undeployed/abc/mail.db").is_file());
        keys::check_password_with(&accounts.dir(&two), PASSWORD, &keys::TEST_POLICY).unwrap();
    }

    #[test]
    fn a_wrong_password_deletes_nothing_and_counts_as_a_failed_attempt() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        let id = AccountId::Extra("c".repeat(32));
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        real_account(&accounts.dir(&id));
        let before = entries(&accounts.dir(&id));
        let error = delete_with(&accounts, &id, "otra", false).unwrap_err();
        assert!(matches!(error, DeleteError::Key(KeyError::Locked)), "{error:?}");
        // Only the failed-attempt counter appeared (the same one unlocking uses), and the lock file.
        let mut expected = before.clone();
        expected.extend([ATTEMPTS_FILE_NAME.to_owned(), LOCK_FILE_NAME.to_owned()]);
        expected.sort();
        expected.dedup();
        assert_eq!(entries(&accounts.dir(&id)), expected);
        assert_eq!(ids(&accounts).len(), 2);
        // From the 5th failure on, a wait: then even the right password is not checked.
        for _ in 0..4 {
            let _ = delete_with(&accounts, &id, "otra", false);
        }
        let error = delete_with(&accounts, &id, PASSWORD, false).unwrap_err();
        assert!(matches!(error, DeleteError::Key(KeyError::TooManyAttempts { .. })), "{error:?}");
        assert!(accounts.has_seed(&id));
    }

    #[test]
    fn only_listed_accounts_can_be_deleted() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        // Never a path: these do not even parse as ids.
        for bad in ["../x", "..", "accounts/../main", "/tmp", "a\\b"] {
            assert_eq!(AccountId::parse(bad), None, "{bad:?}");
        }
        // A valid id without a folder, or a folder without a seed.
        let missing = AccountId::Extra("d".repeat(32));
        assert!(matches!(accounts.prepare_delete(&missing, false), Err(DeleteError::NotFound)));
        let empty = accounts.create(Network::Undeployed).unwrap();
        fs::write(accounts.dir(&empty).join("algo"), b"x").unwrap();
        assert!(matches!(accounts.prepare_delete(&empty, false), Err(DeleteError::NotFound)));
        assert!(accounts.dir(&empty).join("algo").exists());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_followed() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        real_account(dir.path());
        real_account(outside.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        // The account's folder is a link to a folder elsewhere: refused, the other folder untouched.
        fs::create_dir_all(dir.path().join(ACCOUNTS_DIR)).unwrap();
        let linked = AccountId::Extra("e".repeat(32));
        std::os::unix::fs::symlink(outside.path(), accounts.dir(&linked)).unwrap();
        assert!(matches!(accounts.prepare_delete(&linked, false), Err(DeleteError::NotFound)));
        assert!(outside.path().join(SEED_FILE_NAME).is_file());
        // A link inside the account's folder is removed as a link: what it points to stays.
        let id = AccountId::Extra("f".repeat(32));
        real_account(&accounts.dir(&id));
        std::os::unix::fs::symlink(outside.path(), accounts.dir(&id).join("enlace")).unwrap();
        std::os::unix::fs::symlink(outside.path().join(SEED_FILE_NAME), accounts.dir(&id).join("enlace-fichero")).unwrap();
        delete_with(&accounts, &id, PASSWORD, false).unwrap();
        assert!(!accounts.dir(&id).exists());
        assert!(outside.path().join(SEED_FILE_NAME).is_file());
        assert!(outside.path().join(NETWORKS_DIR).join("undeployed/abc/mail.db").is_file());
        fs::remove_file(accounts.dir(&linked)).unwrap();
        // `accounts/` itself a link: refused too.
        fs::remove_dir_all(dir.path().join(ACCOUNTS_DIR)).unwrap();
        let other = tempfile::tempdir().unwrap();
        real_account(&other.path().join("0".repeat(32)));
        std::os::unix::fs::symlink(other.path(), dir.path().join(ACCOUNTS_DIR)).unwrap();
        let through = AccountId::Extra("0".repeat(32));
        assert!(matches!(accounts.prepare_delete(&through, false), Err(DeleteError::NotFound)));
        assert!(other.path().join("0".repeat(32)).join(SEED_FILE_NAME).is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_swapped_for_a_link_after_the_check_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        real_account(dir.path());
        real_account(outside.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let id = AccountId::Extra("7".repeat(32));
        real_account(&accounts.dir(&id));
        let deletion = accounts.prepare_delete(&id, false).unwrap();
        // While the password is being checked, the folder becomes a link to another account's folder.
        fs::rename(accounts.dir(&id), dir.path().join("apartada")).unwrap();
        std::os::unix::fs::symlink(outside.path(), accounts.dir(&id)).unwrap();
        assert_eq!(accounts.delete(deletion).unwrap_err().kind(), io::ErrorKind::NotFound);
        // What `real_account` left there, untouched.
        assert_eq!(entries(outside.path()), [NAME_FILE, ATTEMPTS_FILE_NAME, NETWORKS_DIR, SEED_FILE_NAME]);
        assert!(outside.path().join(NETWORKS_DIR).join("undeployed/abc/mail.db").is_file());
    }

    #[test]
    fn deleting_account_1_removes_only_its_own_files() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let other = AccountId::Extra("1".repeat(32));
        real_account(&accounts.dir(&other));
        accounts.choose(&other).unwrap();
        // Left by older versions, which restarted the app to switch accounts: not account 1's.
        fs::write(dir.path().join("window-state"), b"").unwrap();
        fs::write(dir.path().join("desconocido"), b"x").unwrap();
        fs::write(dir.path().join("seed.v1.0011223344556677.tmp"), b"old").unwrap();
        fs::write(dir.path().join(format!("{NAME_FILE}.8899aabbccddeeff.tmp")), b"old").unwrap();
        fs::write(dir.path().join(format!("{SHOW_ACCOUNTS_FILE}.0011223344556677.tmp")), b"x").unwrap();
        // Its name and the number of its automatic name, as Settings leaves them.
        accounts.set_name(&AccountId::Main, "Perfil 7").unwrap();
        accounts.set_name(&AccountId::Main, "Casa").unwrap();
        assert_eq!(fs::read_to_string(dir.path().join(NUMBER_FILE)).unwrap(), "7");
        fs::write(dir.path().join(format!("{NUMBER_FILE}.8899aabbccddeeff.tmp")), b"7").unwrap();
        delete_with(&accounts, &AccountId::Main, PASSWORD, false).unwrap();
        // Its seed, data, name and temp files are gone. The profile folder's own files, the other account and anything
        // unknown stay, and so does account 1's lock file.
        let not_its_own = format!("{SHOW_ACCOUNTS_FILE}.0011223344556677.tmp");
        assert_eq!(
            entries(dir.path()),
            [ACCOUNTS_DIR, CURRENT_FILE, "desconocido", LOCK_FILE_NAME, &not_its_own, "window-state"]
        );
        assert_eq!(ids(&accounts), ["1".repeat(32)]);
        assert!(accounts.dir(&other).join(NETWORKS_DIR).join("undeployed/abc/mail.db").is_file());
        assert_eq!(fs::read_to_string(dir.path().join(CURRENT_FILE)).unwrap(), other.as_str());
        // A new account 1 created there later inherits neither the old name nor the old number.
        keys::create_with(dir.path(), PASSWORD, &keys::TEST_POLICY).unwrap();
        let first = &Accounts::at_startup(dir.path().to_path_buf()).list().unwrap()[0];
        assert_eq!((first.id.as_str(), first.name.as_deref(), first.auto_number), (MAIN_ID, None, 1));
    }

    #[test]
    fn an_account_open_in_another_window_is_not_touched() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        let id = AccountId::Extra("2".repeat(32));
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        real_account(&accounts.dir(&id));
        let before = entries(&accounts.dir(&id));
        let window = ProfileLock::acquire(&accounts.dir(&id)).unwrap();
        assert!(matches!(delete_with(&accounts, &id, PASSWORD, false), Err(DeleteError::InUse)));
        let window_main = ProfileLock::acquire(dir.path()).unwrap();
        assert!(matches!(delete_with(&accounts, &AccountId::Main, PASSWORD, false), Err(DeleteError::InUse)));
        let mut expected = before;
        expected.push(LOCK_FILE_NAME.to_owned());
        expected.sort();
        assert_eq!(entries(&accounts.dir(&id)), expected);
        assert!(accounts.has_seed(&AccountId::Main));
        drop((window, window_main));
        delete_with(&accounts, &id, PASSWORD, false).unwrap();
    }

    #[test]
    fn a_cold_start_shows_the_list_whenever_a_profile_has_a_seed() {
        let dir = tempfile::tempdir().unwrap();
        // No profile at all, then account 1 empty (a first run): straight to create or restore.
        assert!(!Accounts::at_startup(dir.path().to_path_buf()).list_first_at_startup());
        fs::write(dir.path().join("something"), b"x").unwrap();
        assert!(!Accounts::at_startup(dir.path().to_path_buf()).list_first_at_startup());
        // One profile with a seed: the list, even though it is the only one.
        seed(dir.path());
        assert!(Accounts::at_startup(dir.path().to_path_buf()).list_first_at_startup());
        // Two, with the second one open: the list too.
        let id = "4".repeat(32);
        seed(&dir.path().join(ACCOUNTS_DIR).join(&id));
        fs::write(dir.path().join(CURRENT_FILE), &id).unwrap();
        assert!(Accounts::at_startup(dir.path().to_path_buf()).list_first_at_startup());
        // An empty account left open ("Nuevo perfil", then the app closed) next to saved ones: the list, to choose.
        let empty = "5".repeat(32);
        let empty_dir = dir.path().join(ACCOUNTS_DIR).join(&empty);
        fsutil::ensure_private_dir(&empty_dir).unwrap();
        fs::write(empty_dir.join("something"), b"x").unwrap();
        fs::write(dir.path().join(CURRENT_FILE), &empty).unwrap();
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        assert_eq!(accounts.current(), &AccountId::Extra(empty));
        assert!(accounts.list_first_at_startup());
    }

    #[test]
    fn deleting_the_open_account_opens_the_list_or_the_welcome_screen() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        let id = AccountId::Extra("3".repeat(32));
        real_account(&dir.path().join(ACCOUNTS_DIR).join(id.as_str()));
        fs::write(dir.path().join(CURRENT_FILE), id.as_str()).unwrap();
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        assert_eq!(accounts.current(), &id);
        // This process holds the open account's lock (as `AppState::profile_lock`).
        let own = ProfileLock::acquire(&accounts.current_dir()).unwrap();
        delete_with(&accounts, &id, PASSWORD, true).unwrap();
        // While the lock is held the folder may stay with that file only (Windows). The next account is the one left,
        // with the list first.
        assert!(!accounts.dir(&id).exists() || entries(&accounts.dir(&id)) == [LOCK_FILE_NAME]);
        assert!(accounts.choose_after_delete().unwrap());
        drop(own);
        assert_eq!(fs::read_to_string(dir.path().join(CURRENT_FILE)).unwrap(), MAIN_ID);
        let next = Accounts::at_startup(dir.path().to_path_buf());
        assert_eq!(next.current(), &AccountId::Main);
        assert!(!next.dir(&id).exists(), "the leftover folder is removed at startup");
        assert!(take_show_accounts(dir.path()));
        assert!(!take_show_accounts(dir.path()), "only once");
        // Then account 1, open too: nothing is left, so the welcome screen and no list.
        let own = ProfileLock::acquire(dir.path()).unwrap();
        delete_with(&next, &AccountId::Main, PASSWORD, true).unwrap();
        assert!(!next.choose_after_delete().unwrap());
        drop(own);
        assert_eq!(fs::read_to_string(dir.path().join(CURRENT_FILE)).unwrap(), MAIN_ID);
        assert!(!take_show_accounts(dir.path()));
        assert!(next.list().unwrap().is_empty());
    }

    #[test]
    fn after_deleting_the_open_account_one_free_of_other_windows_opens() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        let (gone, other) = (AccountId::Extra("4".repeat(32)), AccountId::Extra("5".repeat(32)));
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        real_account(&accounts.dir(&gone));
        real_account(&accounts.dir(&other));
        let _main_elsewhere = ProfileLock::acquire(dir.path()).unwrap();
        delete_with(&accounts, &gone, PASSWORD, false).unwrap();
        assert!(accounts.choose_after_delete().unwrap());
        assert_eq!(fs::read_to_string(dir.path().join(CURRENT_FILE)).unwrap(), other.as_str());
    }

    #[test]
    fn a_deleted_account_named_in_current_account_no_longer_opens() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        let id = AccountId::Extra("6".repeat(32));
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        real_account(&accounts.dir(&id));
        accounts.choose(&id).unwrap();
        delete_with(&accounts, &id, PASSWORD, false).unwrap();
        assert!(!dir.path().join(CURRENT_FILE).exists());
        assert_eq!(Accounts::at_startup(dir.path().to_path_buf()).current(), &AccountId::Main);
    }

    // ---------- Network ----------

    fn networks(accounts: &Accounts) -> Vec<Option<Network>> {
        accounts.list().unwrap().into_iter().map(|a| a.network).collect()
    }

    #[test]
    fn accounts_from_before_the_network_was_saved_stay_on_the_local_network_untouched() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        let old = AccountId::Extra("a".repeat(32));
        real_account(&dir.path().join(ACCOUNTS_DIR).join(old.as_str()));
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        assert_eq!(networks(&accounts), [Some(Network::Undeployed), Some(Network::Undeployed)]);
        assert_eq!(accounts.network(&AccountId::Main), Some(Network::Undeployed));
        assert_eq!(accounts.network(&old), Some(Network::Undeployed));
        // Nothing is written for them: reading them never migrates anything.
        assert!(!dir.path().join(NETWORK_FILE).exists());
        assert!(!accounts.dir(&old).join(NETWORK_FILE).exists());
        // An empty account 1 (a first run) too.
        let empty = tempfile::tempdir().unwrap();
        let first_run = Accounts::at_startup(empty.path().to_path_buf());
        assert_eq!(first_run.network(&AccountId::Main), Some(Network::Undeployed));
    }

    /// The first-run network may change one day; the accounts from before saving the network must not move
    /// with it. With any first-run network, an account with a seed and no `account-network` stays local, and only an
    /// empty one takes the first-run network.
    #[test]
    fn changing_the_first_run_network_never_moves_an_old_account() {
        let old = tempfile::tempdir().unwrap();
        real_account(old.path());
        let empty = tempfile::tempdir().unwrap();
        for first_run in Network::ALL {
            assert_eq!(network_in(old.path(), first_run), Some(Network::Undeployed), "{first_run:?}");
            assert_eq!(network_in(empty.path(), first_run), Some(first_run));
        }
        assert!(!old.path().join(NETWORK_FILE).exists(), "reading writes nothing");
        assert_eq!(read_network(empty.path()), Some(crate::network::FIRST_RUN));
        assert_eq!(read_network(old.path()), Some(crate::network::LEGACY));
    }

    #[test]
    fn a_new_account_keeps_the_network_chosen_for_it() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let preprod = accounts.create(Network::Preprod).unwrap();
        assert_eq!(fs::read_to_string(accounts.dir(&preprod).join(NETWORK_FILE)).unwrap(), "preprod");
        // It opens on preprod after a restart, as soon as it is the current one.
        let reopened = Accounts::at_startup(dir.path().to_path_buf());
        assert_eq!(reopened.current(), &preprod);
        assert_eq!(reopened.network(reopened.current()), Some(Network::Preprod));
        real_account(&accounts.dir(&preprod));
        assert_eq!(networks(&reopened), [Some(Network::Undeployed), Some(Network::Preprod)]);
        let local = accounts.create(Network::Undeployed).unwrap();
        assert_eq!(fs::read_to_string(accounts.dir(&local).join(NETWORK_FILE)).unwrap(), "undeployed");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(accounts.dir(&preprod).join(NETWORK_FILE)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_network_file_that_cannot_be_read_is_never_guessed() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let path = dir.path().join(NETWORK_FILE);
        let long = "x".repeat(300);
        for bytes in [&b""[..], b"mainnet", b"Preprod", b"local", b"\xff\xfe", b"preprod\0", long.as_bytes()] {
            fs::write(&path, bytes).unwrap();
            assert_eq!(accounts.network(&AccountId::Main), None, "{bytes:?}");
            assert_eq!(networks(&accounts), [None], "the list shows it too");
        }
        // Written by hand with a line break: still the network.
        fs::write(&path, "preprod\n").unwrap();
        assert_eq!(accounts.network(&AccountId::Main), Some(Network::Preprod));
        // A folder in its place is not read.
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(accounts.network(&AccountId::Main), None);
    }

    #[test]
    fn the_network_changes_only_before_the_seed() {
        let dir = tempfile::tempdir().unwrap();
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        // Account 1 still empty (a first run): it takes the network chosen on "Nuevo perfil".
        accounts.set_network(&AccountId::Main, Network::Preprod).unwrap();
        assert_eq!(accounts.network(&AccountId::Main), Some(Network::Preprod));
        accounts.set_network(&AccountId::Main, Network::Undeployed).unwrap();
        assert_eq!(accounts.network(&AccountId::Main), Some(Network::Undeployed));
        // With a seed it never changes: its data and addresses belong to that network.
        real_account(dir.path());
        let error = accounts.set_network(&AccountId::Main, Network::Preprod).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(accounts.network(&AccountId::Main), Some(Network::Undeployed));
    }

    /// Before its seed, an account without `account-network` gets it, in the format it is read in, private and with
    /// no temp file left; the pin then survives any change of the first-run network.
    #[test]
    fn pinning_writes_the_network_of_an_account_without_one() {
        for network in Network::ALL {
            let dir = tempfile::tempdir().unwrap();
            let profile = dir.path().join("profile");
            assert!(pin_network(&profile, network).unwrap(), "{network:?}");
            assert_eq!(fs::read_to_string(profile.join(NETWORK_FILE)).unwrap(), network.id());
            let names: Vec<_> = fs::read_dir(&profile).unwrap().map(|e| e.unwrap().file_name()).collect();
            assert_eq!(names, [NETWORK_FILE], "the folder is created and no temp file stays");
            seed(&profile);
            for first_run in Network::ALL {
                assert_eq!(network_in(&profile, first_run), Some(network));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(profile.join(NETWORK_FILE)).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600);
            }
        }
    }

    /// A network already there (chosen on "Nuevo perfil", or even damaged) is never replaced.
    #[test]
    fn pinning_never_replaces_a_network_already_there() {
        let dir = tempfile::tempdir().unwrap();
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let chosen = accounts.create(Network::Preprod).unwrap();
        assert!(!pin_network(&accounts.dir(&chosen), Network::Undeployed).unwrap());
        assert_eq!(fs::read_to_string(accounts.dir(&chosen).join(NETWORK_FILE)).unwrap(), "preprod");
        for damaged in [&b"mainnet"[..], b""] {
            fs::write(dir.path().join(NETWORK_FILE), damaged).unwrap();
            assert!(!pin_network(dir.path(), Network::Undeployed).unwrap());
            assert_eq!(fs::read(dir.path().join(NETWORK_FILE)).unwrap(), damaged);
        }
    }

    /// An account that already has a seed and no `account-network` (from before that file) is never given one: it
    /// keeps reading as the local network, whatever the first-run network.
    #[test]
    fn pinning_leaves_an_account_with_a_seed_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        assert!(!pin_network(dir.path(), Network::Preprod).unwrap());
        assert!(!dir.path().join(NETWORK_FILE).exists());
        assert_eq!(read_network(dir.path()), Some(crate::network::LEGACY));
    }

    #[test]
    fn unpinning_takes_back_the_network_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(pin_network(dir.path(), Network::Preprod).unwrap());
        unpin_network(dir.path());
        assert!(!dir.path().join(NETWORK_FILE).exists());
        unpin_network(dir.path()); // nothing there: nothing to do
        assert!(pin_network(dir.path(), Network::Preprod).unwrap());
        seed(dir.path());
        unpin_network(dir.path());
        assert_eq!(read_network(dir.path()), Some(Network::Preprod), "a seed keeps its network");
    }

    #[test]
    fn new_profile_creates_an_account_when_the_open_one_has_a_seed() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let NewAccount::Created(id) = new_profile(&accounts, Network::Preprod) else { panic!("not created") };
        assert_ne!(id, AccountId::Main);
        let next = Accounts::at_startup(dir.path().to_path_buf());
        assert_eq!((next.current(), next.network(&id)), (&id, Some(Network::Preprod)));
        assert_eq!(accounts.network(&AccountId::Main), Some(Network::Undeployed), "the open one is untouched");
    }

    #[test]
    fn new_profile_on_the_network_of_the_empty_open_account_only_saves_that_network() {
        let dir = tempfile::tempdir().unwrap();
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        assert!(!network_chosen(dir.path()), "a first run asks for the network");
        assert_eq!(new_profile(&accounts, crate::network::FIRST_RUN), NewAccount::AlreadyOpen);
        assert_eq!(fs::read_to_string(dir.path().join(NETWORK_FILE)).unwrap(), crate::network::FIRST_RUN.id());
        assert!(network_chosen(dir.path()), "never asked again");
        assert!(!dir.path().join(ACCOUNTS_DIR).exists(), "no other account prepared");
        // Asked again on that network: nothing more changes.
        assert_eq!(new_profile(&accounts, crate::network::FIRST_RUN), NewAccount::AlreadyOpen);
        assert_eq!(accounts.network(&AccountId::Main), Some(crate::network::FIRST_RUN));
    }

    /// "Nuevo perfil" (or the network step) on the open account, opened as it was opened: on its saved network (what
    /// `crate::opening_network` gives every account but an empty first-run one where its default is not available).
    fn new_profile(accounts: &Accounts, network: Network) -> NewAccount {
        accounts.prepare_new(network, accounts.network(accounts.current())).unwrap()
    }

    /// Account 1 of a first run opened on another network than its default (that one is not available here): choosing
    /// the network it is open on keeps it open and saves that one; choosing its default opens it again on it.
    #[test]
    fn the_network_step_counts_the_network_the_empty_account_opened_on() {
        let dir = tempfile::tempdir().unwrap();
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        assert_eq!(accounts.network(&AccountId::Main), Some(crate::network::FIRST_RUN));
        let opened_on = Some(Network::Preprod);
        assert_eq!(accounts.prepare_new(Network::Preprod, opened_on).unwrap(), NewAccount::AlreadyOpen);
        assert_eq!(fs::read_to_string(dir.path().join(NETWORK_FILE)).unwrap(), "preprod");
        assert!(!dir.path().join(ACCOUNTS_DIR).exists(), "no other account prepared");
        let other = tempfile::tempdir().unwrap();
        let accounts = Accounts::at_startup(other.path().to_path_buf());
        assert_eq!(accounts.prepare_new(Network::Undeployed, opened_on).unwrap(), NewAccount::Changed);
        assert_eq!(accounts.network(&AccountId::Main), Some(Network::Undeployed));
    }

    /// Only account 1 of a first run asks for its network: an account with a seed (also an old one, without
    /// `account-network`) or with its network saved does not.
    #[test]
    fn only_an_empty_account_without_its_network_has_it_unchosen() {
        let empty = tempfile::tempdir().unwrap();
        assert!(!network_chosen(empty.path()));
        let old = tempfile::tempdir().unwrap();
        real_account(old.path());
        assert!(!old.path().join(NETWORK_FILE).exists());
        assert!(network_chosen(old.path()));
        let pinned = tempfile::tempdir().unwrap();
        assert!(pin_network(pinned.path(), Network::Preprod).unwrap());
        assert!(network_chosen(pinned.path()));
    }

    #[test]
    fn new_profile_on_another_network_changes_the_empty_open_account() {
        let dir = tempfile::tempdir().unwrap();
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        assert_eq!(new_profile(&accounts, Network::Preprod), NewAccount::Changed);
        assert_eq!(accounts.network(&AccountId::Main), Some(Network::Preprod));
        assert!(!dir.path().join(ACCOUNTS_DIR).exists(), "the same account, not another one");
        // Asked again on that network: nothing more changes.
        assert_eq!(new_profile(&accounts, Network::Preprod), NewAccount::AlreadyOpen);
        assert_eq!(new_profile(&accounts, Network::Undeployed), NewAccount::Changed);
        assert_eq!(accounts.network(&AccountId::Main), Some(Network::Undeployed));
    }

    #[test]
    fn a_network_that_cannot_be_removed_when_deleting_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        // Something that cannot be removed as a file in its place.
        fs::create_dir(dir.path().join(NETWORK_FILE)).unwrap();
        fs::write(dir.path().join(NETWORK_FILE).join("x"), b"x").unwrap();
        let error = delete_with(&accounts, &AccountId::Main, PASSWORD, false).unwrap_err();
        assert!(matches!(error, DeleteError::Io(_)), "{error:?}");
        // The seed went first: the account is no longer listed, and its network is not guessed until chosen again.
        assert!(!accounts.has_seed(&AccountId::Main));
        assert_eq!(accounts.network(&AccountId::Main), None);
    }

    #[test]
    fn an_abandoned_new_account_with_its_network_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let id = accounts.create(Network::Preprod).unwrap();
        drop(ProfileLock::acquire(&accounts.dir(&id)).unwrap());
        accounts.choose(&AccountId::Main).unwrap();
        Accounts::at_startup(dir.path().to_path_buf());
        assert!(!accounts.dir(&id).exists());
        // With anything else in it, it stays.
        let kept = accounts.create(Network::Preprod).unwrap();
        fs::write(accounts.dir(&kept).join(ATTEMPTS_FILE_NAME), b"x").unwrap();
        accounts.choose(&AccountId::Main).unwrap();
        Accounts::at_startup(dir.path().to_path_buf());
        assert!(accounts.dir(&kept).join(NETWORK_FILE).exists());
    }

    #[test]
    fn deleting_an_account_removes_its_network_after_its_seed() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        save_network(dir.path(), Network::Preprod);
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let other = AccountId::Extra("3".repeat(32));
        real_account(&accounts.dir(&other));
        write_small_file(&accounts.dir(&other), NETWORK_FILE, b"preprod").unwrap();
        delete_with(&accounts, &other, PASSWORD, false).unwrap();
        assert!(!accounts.dir(&other).exists());
        // Account 1: its network is its own and goes too, so an account 1 created there later starts on the local one.
        delete_with(&accounts, &AccountId::Main, PASSWORD, false).unwrap();
        assert!(!dir.path().join(NETWORK_FILE).exists());
        assert_eq!(accounts.network(&AccountId::Main), Some(Network::Undeployed));
        assert!(main_owned(NETWORK_FILE) && main_owned(&format!("{NETWORK_FILE}.0011223344556677.tmp")));
    }

    #[cfg(unix)]
    #[test]
    fn if_deleting_fails_midway_the_account_keeps_its_network() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        let id = AccountId::Extra("4".repeat(32));
        real_account(&accounts.dir(&id));
        write_small_file(&accounts.dir(&id), NETWORK_FILE, b"preprod").unwrap();
        // A folder whose contents cannot be removed: the deletion stops before the seed.
        let stuck = accounts.dir(&id).join("atascada");
        fs::create_dir(&stuck).unwrap();
        fs::write(stuck.join("f"), b"x").unwrap();
        fs::set_permissions(&stuck, fs::Permissions::from_mode(0o500)).unwrap();
        let failed = delete_with(&accounts, &id, PASSWORD, false);
        fs::set_permissions(&stuck, fs::Permissions::from_mode(0o700)).unwrap();
        if failed.is_ok() {
            return; // Running as root: nothing can be made to fail this way.
        }
        assert!(accounts.has_seed(&id));
        assert_eq!(accounts.network(&id), Some(Network::Preprod), "it still opens on its own network");
    }

    /// With its seed still there it is the same installation: a deletion half done never leaves it without its database,
    /// where one signed out from another device has it noted.
    #[cfg(unix)]
    #[test]
    fn if_deleting_fails_midway_the_account_keeps_its_database() {
        use std::os::unix::fs::PermissionsExt;
        // Beside the networks, beside the database's folder, and inside it.
        for stuck in ["atascada", "networks/undeployed/otra", "networks/undeployed/abc/wallet/atascada"] {
            let dir = tempfile::tempdir().unwrap();
            real_account(dir.path());
            let accounts = Accounts::at_startup(dir.path().to_path_buf());
            let id = AccountId::Extra("5".repeat(32));
            let account = accounts.dir(&id);
            real_account(&account);
            let scope = account.join(NETWORKS_DIR).join("undeployed").join("abc");
            fs::write(scope.join("mail.db-wal"), b"wal").unwrap();
            let stuck = account.join(stuck);
            fs::create_dir(&stuck).unwrap();
            fs::write(stuck.join("f"), b"x").unwrap();
            fs::set_permissions(&stuck, fs::Permissions::from_mode(0o500)).unwrap();
            let failed = delete_with(&accounts, &id, PASSWORD, false);
            fs::set_permissions(&stuck, fs::Permissions::from_mode(0o700)).unwrap();
            if failed.is_ok() {
                return; // Running as root: nothing can be made to fail this way.
            }
            assert!(accounts.has_seed(&id));
            assert_eq!(fs::read(scope.join(DATABASE_FILE)).unwrap(), b"db", "{stuck:?}");
            assert_eq!(fs::read(scope.join("mail.db-wal")).unwrap(), b"wal");
            // Repeated, it all goes.
            delete_with(&accounts, &id, PASSWORD, false).unwrap();
            assert!(!account.join(NETWORKS_DIR).exists() && !accounts.has_seed(&id));
        }
    }

    fn save_network(dir: &Path, network: Network) {
        write_small_file(dir, NETWORK_FILE, network.id().as_bytes()).unwrap();
    }

    fn recent(accounts: &Accounts) -> Vec<bool> {
        accounts.list().unwrap().iter().map(|a| a.recent).collect()
    }

    #[test]
    fn the_recent_mark_follows_the_account_entered_not_the_one_chosen() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path());
        let other = AccountId::Extra("7".repeat(32));
        seed(&dir.path().join(ACCOUNTS_DIR).join(other.as_str()));
        // Nothing entered yet (or an installation from before the file): the open account, as before.
        assert_eq!(recent(&Accounts::at_startup(dir.path().to_path_buf())), [true, false]);
        Accounts::at_startup(dir.path().to_path_buf()).mark_entered(&AccountId::Main).unwrap();
        // Choosing the other account opens it, but it is not entered: the mark stays.
        Accounts::at_startup(dir.path().to_path_buf()).choose(&other).unwrap();
        let switched = Accounts::at_startup(dir.path().to_path_buf());
        assert_eq!(switched.current(), &other);
        assert_eq!(recent(&switched), [true, false]);
        let current: Vec<bool> = switched.list().unwrap().iter().map(|a| a.current).collect();
        assert_eq!(current, [false, true]);
        // Entered: the mark moves, and only one account has it.
        switched.mark_entered(&other).unwrap();
        assert_eq!(recent(&switched), [false, true]);
        assert_eq!(fs::read_to_string(dir.path().join(LAST_ENTERED_FILE)).unwrap(), other.as_str());
        // An account without a seed cannot be marked.
        let empty = switched.create(Network::Undeployed).unwrap();
        assert_eq!(switched.mark_entered(&empty).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(recent(&switched), [false, true]);
    }

    #[test]
    fn a_deleted_or_malformed_last_entered_account_marks_none() {
        let dir = tempfile::tempdir().unwrap();
        real_account(dir.path());
        let id = AccountId::Extra("8".repeat(32));
        let accounts = Accounts::at_startup(dir.path().to_path_buf());
        real_account(&accounts.dir(&id));
        let other = AccountId::Extra("9".repeat(32));
        real_account(&accounts.dir(&other));
        accounts.mark_entered(&id).unwrap();
        // Deleting another account leaves the record alone.
        delete_with(&accounts, &other, PASSWORD, false).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join(LAST_ENTERED_FILE)).unwrap(), id.as_str());
        delete_with(&accounts, &id, PASSWORD, false).unwrap();
        // Emptied, not removed: no mark until another one is entered (missing would mark the open account).
        assert_eq!(fs::read_to_string(dir.path().join(LAST_ENTERED_FILE)).unwrap(), "");
        assert_eq!(recent(&Accounts::at_startup(dir.path().to_path_buf())), [false]);
        for text in ["", "rubbish", "../x"] {
            fs::write(dir.path().join(LAST_ENTERED_FILE), text).unwrap();
            assert_eq!(recent(&accounts), [false], "{text:?}");
        }
        accounts.mark_entered(&AccountId::Main).unwrap();
        assert_eq!(recent(&accounts), [true]);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_name_file_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path());
        let elsewhere = dir.path().join("elsewhere");
        fs::write(&elsewhere, "Secreto").unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.path().join(NAME_FILE)).unwrap();
        assert_eq!(names(&Accounts::at_startup(dir.path().to_path_buf())), [None]);
    }
}
