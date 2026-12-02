//! The copy of the recovery phrase to the clipboard and its wipe, done by the system on Windows, outside the webview.
//!
//! The UI hands the phrase here ([`copy_secret`]) instead of copying it itself. It goes to the clipboard together with
//! the three formats Windows reads to keep an item out of the clipboard history (Win+V) and out of the cloud clipboard
//! (synced to the person's other devices): see [`PRIVATE_FORMATS`]. A copy from the webview cannot add them. Then only
//! its fingerprint (SHA-256) is kept. [`WIPE_AFTER`] later, a thread of its own opens the clipboard and empties it, but
//! only if it still holds that same text: if the person copied something else since, in NightMail or in another
//! program, it is left alone. What the clipboard holds is compared here only, by its fingerprint taken in place (no
//! copy of it is made), and never sent to the webview. If the app closes before then, the same wipe runs while it shuts
//! down ([`wipe_at_exit`]).
//!
//! Wiping the phrase from memory is best effort: the copies made here are zeroed, but not the ones out of reach (the
//! IPC message that brought it from the webview and its decoding, or the memory the system frees when the clipboard
//! is emptied).
//!
//! Why here and not from the webview: WebView2 treats a clipboard write without a click or key press (a timer) like a
//! read, and asks the person for permission to "see text and images copied to the clipboard". And a webview that is
//! minimised or hidden may run its timers late. The system clipboard has neither problem, so the wipe happens at 30
//! seconds, whatever the window is doing. The timer is a thread that sleeps, not a webview timer, for the same reason.
//!
//! Any other copy in the app cancels the wipe ([`cancel`]); copying the phrase again starts the count again. On Linux
//! and macOS none of this runs: the UI copies the phrase and wipes it itself, as before (`secretWipe`).

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// How long after copying the phrase it is wiped. The UI says the same (`SECRET_CLEAR_SECONDS` in `pieces.ts`).
pub const WIPE_AFTER: Duration = Duration::from_secs(30);

/// Times the clipboard is tried when another program has it open, and the pause between tries (about one second in
/// all). A program holds it open only for a moment. The wipe runs on its own thread or while the app closes, so it can
/// wait that long.
const OPEN_TRIES: u32 = 40;
const OPEN_PAUSE: Duration = Duration::from_millis(25);

/// The copy runs on the main thread (the window's), so it waits less: about a quarter of a second at most.
const COPY_TRIES: u32 = 10;

/// `CF_UNICODETEXT` (in `Win32_System_Ole`, a large feature for one number).
const CF_UNICODETEXT: u32 = 13;

/// The formats, registered by name, that keep the copied phrase out of the clipboard history and the cloud clipboard
/// ("Cloud Clipboard and Clipboard History Formats" in Microsoft's documentation). The first one takes any data and
/// keeps the item out of both, and also tells clipboard monitors (other programs that watch it) to skip it. The other
/// two take a `DWORD` 0: not in the history, not uploaded. All three, in case a version of Windows reads only some.
const PRIVATE_FORMATS: [&str; 3] =
    ["ExcludeClipboardContentFromMonitorProcessing", "CanIncludeInClipboardHistory", "CanUploadToCloudClipboard"];

/// The data of each private format: a `DWORD` 0.
const NOT_ALLOWED: [u8; 4] = 0u32.to_ne_bytes();

type Fingerprint = [u8; 32];

/// The SHA-256 of `text` without its `\r`: a line break may come back from the clipboard as `\r\n`.
fn fingerprint(text: &str) -> Zeroizing<Fingerprint> {
    fingerprint_of(text.chars())
}

/// The same for text in UTF-16, as the clipboard holds it, without making a string of it. A unit that is not valid
/// UTF-16 counts as U+FFFD.
fn fingerprint_utf16(units: &[u16]) -> Zeroizing<Fingerprint> {
    fingerprint_of(char::decode_utf16(units.iter().copied()).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)))
}

fn fingerprint_of(chars: impl Iterator<Item = char>) -> Zeroizing<Fingerprint> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 4];
    for c in chars.filter(|&c| c != '\r') {
        hasher.update(c.encode_utf8(&mut buf).as_bytes());
    }
    buf.fill(0);
    Zeroizing::new(hasher.finalize().into())
}

/// `text` as `CF_UNICODETEXT` wants it: UTF-16 with a final 0, in bytes. Sized once, so no reallocation leaves a copy
/// behind.
fn unicode_text(text: &str) -> Zeroizing<Vec<u8>> {
    let mut bytes = Zeroizing::new(Vec::with_capacity((text.encode_utf16().count() + 1) * 2));
    for unit in text.encode_utf16().chain(std::iter::once(0)) {
        bytes.extend_from_slice(&unit.to_ne_bytes());
    }
    bytes
}

/// The wipe waiting to happen. Each [`Pending::arm`], [`Pending::cancel`] or [`Pending::take_now`] starts a new
/// generation: the timer of an older one finds nothing to do when it wakes.
struct Pending {
    generation: u64,
    target: Option<Zeroizing<Fingerprint>>,
}

impl Pending {
    const fn new() -> Self {
        Self { generation: 0, target: None }
    }

    /// Waits to wipe `text`, forgetting any earlier one. Returns the generation its timer must bring back.
    fn arm(&mut self, text: &str) -> u64 {
        self.generation += 1;
        self.target = Some(fingerprint(text));
        self.generation
    }

    fn cancel(&mut self) {
        self.generation += 1;
        self.target = None;
    }

    /// The timer of `generation` woke: what it must wipe, if it is still the one waiting (only once).
    fn take_due(&mut self, generation: u64) -> Option<Zeroizing<Fingerprint>> {
        if generation == self.generation { self.target.take() } else { None }
    }

    /// The app is closing: what must be wiped now, if anything, and the generation that does it. Its timer then finds
    /// nothing to do.
    fn take_now(&mut self) -> Option<(u64, Zeroizing<Fingerprint>)> {
        self.generation += 1;
        Some((self.generation, self.target.take()?))
    }
}

/// The system clipboard, behind a trait so the decisions can be tested without it.
pub(crate) trait Clipboard {
    /// A block of system memory with data for the clipboard.
    type Block;
    /// Opens it. `false` if another program has it open right now.
    fn open(&mut self) -> bool;
    /// The fingerprint of the text it holds ([`fingerprint`]), if any. Only while open.
    fn text_fingerprint(&mut self) -> Option<Zeroizing<Fingerprint>>;
    /// Empties it, and from then on this app may put data in it. Only while open. `false` if the system refused.
    fn empty(&mut self) -> bool;
    /// Closes it after [`Clipboard::open`].
    fn close(&mut self);
    /// The number of the format registered under `name`. `None` if the system refused.
    fn format(&mut self, name: &str) -> Option<u32>;
    /// A new block holding `bytes`. `None` without memory.
    fn alloc(&mut self, bytes: &[u8]) -> Option<Self::Block>;
    /// Puts `block` in the clipboard as `format`, and the system owns it from then on. Only while open, after
    /// [`Clipboard::empty`]. If the system refuses, the block comes back, still ours to free.
    fn set(&mut self, format: u32, block: Self::Block) -> Result<(), Self::Block>;
    /// Wipes and frees a block the clipboard did not take.
    fn free(&mut self, block: Self::Block);
}

/// Opens the clipboard, up to `tries` times while another program has it open. `pause` runs between tries.
fn open_retrying(clipboard: &mut impl Clipboard, tries: u32, mut pause: impl FnMut()) -> bool {
    for attempt in 0..tries {
        if clipboard.open() {
            return true;
        }
        if attempt + 1 < tries {
            pause();
        }
    }
    false
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// It still held the phrase, and now it is empty.
    Wiped,
    /// It holds something else (or nothing): left as it is.
    Changed,
    /// Another program kept it open the whole time.
    Busy,
    /// The system did not do it (empty it, or take the phrase and its formats).
    Failed,
    /// The phrase is in it, with its formats ([`put_secret`]).
    Copied,
    /// The wipe was cancelled, or the phrase copied again, while it waited for the clipboard: left as it is.
    Superseded,
}

/// Empties the clipboard if its text is the one of `target` and the wipe is `still_due` once the clipboard is open.
/// Asked then, with the clipboard held, a copy of the phrase made meanwhile (it starts a new generation before opening
/// the clipboard) is never taken for the old one. `pause` runs between tries to open it.
fn wipe_if_holds(
    clipboard: &mut impl Clipboard,
    target: &Fingerprint,
    still_due: impl FnOnce() -> bool,
    pause: impl FnMut(),
) -> Outcome {
    if !open_retrying(clipboard, OPEN_TRIES, pause) {
        return Outcome::Busy;
    }
    if !still_due() {
        clipboard.close();
        return Outcome::Superseded;
    }
    let holds = clipboard.text_fingerprint().is_some_and(|held| *held == *target);
    let outcome = match holds {
        true if clipboard.empty() => Outcome::Wiped,
        true => Outcome::Failed,
        false => Outcome::Changed,
    };
    clipboard.close();
    outcome
}

/// Puts `bytes` in the open clipboard as `format`. A block the system does not take is freed here.
fn place<C: Clipboard>(clipboard: &mut C, format: Option<u32>, bytes: &[u8]) -> bool {
    let Some(format) = format else { return false };
    let Some(block) = clipboard.alloc(bytes) else { return false };
    match clipboard.set(format, block) {
        Ok(()) => true,
        Err(block) => {
            clipboard.free(block);
            false
        }
    }
}

/// Replaces what the clipboard holds with `text` and the [`PRIVATE_FORMATS`]: all of it, or nothing. If any part
/// fails it is emptied before closing, so the phrase never stays there without them (the history takes the item when
/// the clipboard is closed).
fn put_secret<C: Clipboard>(clipboard: &mut C, text: &str, pause: impl FnMut()) -> Outcome {
    let data = unicode_text(text);
    if !open_retrying(clipboard, COPY_TRIES, pause) {
        return Outcome::Busy;
    }
    let done = clipboard.empty()
        && place(clipboard, Some(CF_UNICODETEXT), &data)
        && PRIVATE_FORMATS.iter().all(|name| {
            let format = clipboard.format(name);
            place(clipboard, format, &NOT_ALLOWED)
        });
    if !done {
        clipboard.empty();
    }
    clipboard.close();
    if done { Outcome::Copied } else { Outcome::Failed }
}

/// One wipe for the whole app, as in the UI before.
static PENDING: Mutex<Pending> = Mutex::new(Pending::new());

fn pending() -> MutexGuard<'static, Pending> {
    // A panic while holding it cannot leave it half-changed (each method changes it in one step).
    PENDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether nothing started a new generation since `generation`.
fn current(generation: u64) -> bool {
    pending().generation == generation
}

/// The timer of `generation` woke: wipes the clipboard if that wipe is still due and it still holds the phrase.
fn fire(generation: u64, clipboard: &mut impl Clipboard, pause: impl FnMut()) -> Option<Outcome> {
    let target = pending().take_due(generation)?;
    Some(wipe_if_holds(clipboard, &target, || current(generation), pause))
}

/// Wipes the clipboard now if a wipe is still waiting and it still holds the phrase (the app is closing).
fn wipe_now(clipboard: &mut impl Clipboard, pause: impl FnMut()) -> Option<Outcome> {
    let (generation, target) = pending().take_now()?;
    Some(wipe_if_holds(clipboard, &target, || current(generation), pause))
}

/// Puts the phrase in the clipboard and waits to wipe it: the generation its timer must bring back, or why it was not
/// copied. The wipe waiting until now is dropped first, so its timer, if it already woke and waits for the clipboard,
/// leaves this new copy alone.
fn copy_and_arm(clipboard: &mut impl Clipboard, text: &str, pause: impl FnMut()) -> Result<u64, Outcome> {
    pending().cancel();
    match put_secret(clipboard, text, pause) {
        Outcome::Copied => Ok(pending().arm(text)),
        not_copied => Err(not_copied),
    }
}

#[cfg(windows)]
fn log_outcome(outcome: Option<Outcome>) {
    match outcome {
        Some(Outcome::Busy) => log::warn!("[clipboard] another program kept the clipboard open: phrase not wiped"),
        Some(Outcome::Failed) => log::warn!("[clipboard] the system did not empty the clipboard"),
        Some(outcome) => log::debug!("[clipboard] {outcome:?}"),
        None => {}
    }
}

/// Copies the recovery phrase to the clipboard, out of the clipboard history and the cloud clipboard, and wipes it
/// in [`WIPE_AFTER`] if it is still there then (or when the app closes, if sooner). Copying it again starts the count
/// again. `owner`: the app's window, which the system requires to put data in the clipboard. `text` is zeroed here
/// (best effort, see the module). Returns whether it was copied; when it was not, the clipboard does not hold the
/// phrase. On the main thread: if another program holds the clipboard, the window waits for it up to [`COPY_TRIES`]
/// times [`OPEN_PAUSE`] (about a quarter of a second).
#[cfg(windows)]
pub fn copy_secret(owner: windows_sys::Win32::Foundation::HWND, text: Zeroizing<String>) -> bool {
    let pause = || std::thread::sleep(OPEN_PAUSE);
    let generation = match copy_and_arm(&mut system::SystemClipboard { owner }, &text, pause) {
        Ok(generation) => generation,
        Err(why) => {
            log::warn!("[clipboard] the recovery phrase was not copied: {why:?}");
            return false;
        }
    };
    drop(text);
    let timer = std::thread::Builder::new().name("clipboard-wipe".into()).spawn(move || {
        std::thread::sleep(WIPE_AFTER);
        log_outcome(fire(generation, &mut system::SystemClipboard::unowned(), pause));
    });
    if timer.is_err() {
        // Without its timer the phrase does not stay: it goes away now and the copy counts as failed.
        log_outcome(wipe_now(&mut system::SystemClipboard::unowned(), pause));
        return false;
    }
    true
}

/// While the app shuts down: the phrase copied less than [`WIPE_AFTER`] ago is wiped now, if the clipboard still
/// holds it. On the main thread, which then waits up to about one second if another program keeps the clipboard
/// open (the app is closing anyway). Nothing to do outside Windows.
pub fn wipe_at_exit() {
    #[cfg(windows)]
    log_outcome(wipe_now(&mut system::SystemClipboard::unowned(), || std::thread::sleep(OPEN_PAUSE)));
}

/// After any other copy in the app: the phrase is no longer in the clipboard, so nothing is wiped.
pub fn cancel() {
    pending().cancel();
}

#[cfg(windows)]
mod system {
    use windows_sys::Win32::Foundation::{GlobalFree, HWND};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
    use zeroize::{Zeroize, Zeroizing};

    use super::{CF_UNICODETEXT, Fingerprint, fingerprint_utf16};

    /// The clipboard, opened for `owner`. Null to read and empty it only: the system refuses data put in it after
    /// emptying it without a window.
    pub struct SystemClipboard {
        pub owner: HWND,
    }

    impl SystemClipboard {
        pub fn unowned() -> Self {
            Self { owner: std::ptr::null_mut() }
        }
    }

    /// A block from `GlobalAlloc(GMEM_MOVEABLE)`, as `SetClipboardData` requires.
    pub struct Block(*mut core::ffi::c_void);

    impl super::Clipboard for SystemClipboard {
        type Block = Block;

        fn open(&mut self) -> bool {
            // SAFETY: `owner` is null or the app's live window, on its own thread (the command runs on the main one).
            unsafe { OpenClipboard(self.owner) != 0 }
        }

        fn text_fingerprint(&mut self) -> Option<Zeroizing<Fingerprint>> {
            // SAFETY: the clipboard is open (`open`), so the handle stays valid until `close`. It is a global memory
            // block of `GlobalSize` bytes, read only between `GlobalLock` and `GlobalUnlock`, and up to its first 0.
            // The text is hashed where it is: no copy of it is made.
            unsafe {
                let handle = GetClipboardData(CF_UNICODETEXT);
                if handle.is_null() {
                    return None;
                }
                let size = GlobalSize(handle);
                let start = GlobalLock(handle).cast::<u16>();
                if start.is_null() {
                    return None;
                }
                let units = std::slice::from_raw_parts(start, size / 2);
                let len = units.iter().position(|&u| u == 0).unwrap_or(units.len());
                let held = fingerprint_utf16(&units[..len]);
                GlobalUnlock(handle);
                Some(held)
            }
        }

        fn empty(&mut self) -> bool {
            // SAFETY: the clipboard is open (`open`).
            unsafe { EmptyClipboard() != 0 }
        }

        fn close(&mut self) {
            // SAFETY: opened by `open` on this same thread.
            unsafe { CloseClipboard() };
        }

        fn format(&mut self, name: &str) -> Option<u32> {
            let name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: `name` is a UTF-16 string ending in 0 that lives through the call.
            let format = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
            (format != 0).then_some(format)
        }

        fn alloc(&mut self, bytes: &[u8]) -> Option<Block> {
            // SAFETY: a new block of `bytes.len()` bytes, written only between `GlobalLock` and `GlobalUnlock`, and
            // freed here if it cannot be locked.
            unsafe {
                let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
                if handle.is_null() {
                    return None;
                }
                let start = GlobalLock(handle).cast::<u8>();
                if start.is_null() {
                    GlobalFree(handle);
                    return None;
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), start, bytes.len());
                GlobalUnlock(handle);
                Some(Block(handle))
            }
        }

        fn set(&mut self, format: u32, block: Block) -> Result<(), Block> {
            // SAFETY: the clipboard is open for `owner` and was emptied; on success the system owns the block.
            let taken = unsafe { SetClipboardData(format, block.0) };
            if taken.is_null() { Err(block) } else { Ok(()) }
        }

        fn free(&mut self, block: Block) {
            // SAFETY: a block from `alloc` that the clipboard did not take: still ours. Zeroed between `GlobalLock` and
            // `GlobalUnlock`, then freed once.
            unsafe {
                let size = GlobalSize(block.0);
                let start = GlobalLock(block.0).cast::<u8>();
                if !start.is_null() {
                    std::slice::from_raw_parts_mut(start, size).zeroize();
                    GlobalUnlock(block.0);
                }
                GlobalFree(block.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHRASE: &str = "abandon ability able about above absent absorb abstract absurd abuse access accident";

    /// A clipboard in memory: `busy` tries fail to open it, and it records what was done. Blocks are numbered, and
    /// each one is held by the test (allocated), by the clipboard (set) or freed.
    #[derive(Default)]
    struct Fake {
        text: Option<String>,
        busy: u32,
        refuse_empty: bool,
        open: bool,
        opens: u32,
        emptied: bool,
        /// Emptied since it was opened: only then may data be set.
        may_set: bool,
        /// What it holds besides the text, by format.
        placed: Vec<(u32, Vec<u8>)>,
        blocks: Vec<Vec<u8>>,
        freed: Vec<usize>,
        /// The registered names, by format number (100 + position).
        names: Vec<String>,
        refuse_name: Option<&'static str>,
        /// Allocations that work before one fails.
        allocs_left: Option<u32>,
        refuse_set: Option<u32>,
    }

    impl Fake {
        fn holding(text: &str) -> Self {
            Self { text: Some(text.into()), ..Self::default() }
        }

        fn name(&self, format: u32) -> &str {
            if format == CF_UNICODETEXT { "CF_UNICODETEXT" } else { &self.names[(format - 100) as usize] }
        }

        /// The formats it holds, by name, and their data.
        fn holds(&self) -> Vec<(&str, &[u8])> {
            self.placed.iter().map(|(f, data)| (self.name(*f), data.as_slice())).collect()
        }

        /// Every block was taken by the clipboard or freed, and the freed ones were wiped.
        fn assert_nothing_leaked(&self, taken: usize) {
            assert_eq!(self.freed.len() + taken, self.blocks.len(), "blocks neither taken nor freed");
            for &block in &self.freed {
                assert!(self.blocks[block].iter().all(|&b| b == 0), "freed without wiping it");
            }
        }
    }

    impl Clipboard for Fake {
        type Block = usize;

        fn open(&mut self) -> bool {
            assert!(!self.open, "opened twice");
            self.opens += 1;
            if self.busy > 0 {
                self.busy -= 1;
                return false;
            }
            self.open = true;
            self.may_set = false;
            true
        }
        fn text_fingerprint(&mut self) -> Option<Zeroizing<Fingerprint>> {
            assert!(self.open, "read while closed");
            let units: Option<Vec<u16>> = self.text.as_ref().map(|text| text.encode_utf16().collect());
            units.map(|units| fingerprint_utf16(&units))
        }
        fn empty(&mut self) -> bool {
            assert!(self.open, "emptied while closed");
            if self.refuse_empty {
                return false;
            }
            self.text = None;
            self.placed.clear();
            self.emptied = true;
            self.may_set = true;
            true
        }
        fn close(&mut self) {
            assert!(self.open, "closed while closed");
            self.open = false;
        }
        fn format(&mut self, name: &str) -> Option<u32> {
            if self.refuse_name == Some(name) {
                return None;
            }
            let at = self.names.iter().position(|n| n == name).unwrap_or_else(|| {
                self.names.push(name.into());
                self.names.len() - 1
            });
            Some(100 + at as u32)
        }
        fn alloc(&mut self, bytes: &[u8]) -> Option<usize> {
            if let Some(left) = &mut self.allocs_left {
                if *left == 0 {
                    return None;
                }
                *left -= 1;
            }
            self.blocks.push(bytes.to_vec());
            Some(self.blocks.len() - 1)
        }
        fn set(&mut self, format: u32, block: usize) -> Result<(), usize> {
            assert!(self.open && self.may_set, "set without opening and emptying it");
            if self.refuse_set == Some(format) {
                return Err(block);
            }
            let data = self.blocks[block].clone();
            if format == CF_UNICODETEXT {
                let units: Vec<u16> = data.chunks(2).map(|c| u16::from_ne_bytes([c[0], c[1]])).collect();
                assert_eq!(units.last(), Some(&0), "the text ends in 0");
                self.text = Some(String::from_utf16(&units[..units.len() - 1]).unwrap());
            }
            self.placed.push((format, data));
            Ok(())
        }
        fn free(&mut self, block: usize) {
            assert!(!self.freed.contains(&block), "freed twice");
            self.blocks[block].fill(0);
            self.freed.push(block);
        }
    }

    fn armed(text: &str) -> (Pending, u64) {
        let mut pending = Pending::new();
        let generation = pending.arm(text);
        (pending, generation)
    }

    #[test]
    fn the_phrase_is_copied_with_the_formats_that_keep_it_out_of_history_and_cloud() {
        let mut clipboard = Fake::holding("what was there before");
        assert_eq!(put_secret(&mut clipboard, PHRASE, || {}), Outcome::Copied);
        assert!(!clipboard.open);
        assert_eq!(clipboard.text.as_deref(), Some(PHRASE));
        let zero: &[u8] = &0u32.to_ne_bytes();
        let held = clipboard.holds();
        assert_eq!(held.len(), 4);
        assert_eq!(held[0].0, "CF_UNICODETEXT");
        assert_eq!(
            held[1..],
            [
                ("ExcludeClipboardContentFromMonitorProcessing", zero),
                ("CanIncludeInClipboardHistory", zero),
                ("CanUploadToCloudClipboard", zero),
            ]
        );
        clipboard.assert_nothing_leaked(4);
    }

    #[test]
    fn the_text_goes_as_utf16_ending_in_zero() {
        let bytes = unicode_text("añ");
        let expected: Vec<u8> = [0x61u16, 0xF1, 0].iter().flat_map(|u| u.to_ne_bytes()).collect();
        assert_eq!(*bytes, expected);
        assert_eq!(bytes.capacity(), bytes.len(), "sized once: no reallocated copy left behind");
    }

    #[test]
    fn if_any_part_fails_the_clipboard_is_left_empty_and_every_block_freed() {
        let refuse_text = Fake { refuse_set: Some(CF_UNICODETEXT), ..Fake::holding("before") };
        let refuse_history = Fake { refuse_set: Some(101), ..Fake::holding("before") };
        let no_memory = Fake { allocs_left: Some(2), ..Fake::holding("before") };
        let no_memory_at_once = Fake { allocs_left: Some(0), ..Fake::holding("before") };
        let unknown_format = Fake { refuse_name: Some("CanUploadToCloudClipboard"), ..Fake::holding("before") };
        let cases =
            [(refuse_text, 0), (refuse_history, 2), (no_memory, 2), (no_memory_at_once, 0), (unknown_format, 3)];
        for (n, (mut clipboard, taken)) in cases.into_iter().enumerate() {
            assert_eq!(put_secret(&mut clipboard, PHRASE, || {}), Outcome::Failed, "case {n}");
            assert!(clipboard.text.is_none() && clipboard.placed.is_empty(), "case {n}: nothing stays in it");
            assert!(!clipboard.open, "case {n}");
            clipboard.assert_nothing_leaked(taken);
        }
        // A refused block is freed (and wiped) here.
        let mut clipboard = Fake { refuse_set: Some(CF_UNICODETEXT), ..Fake::default() };
        put_secret(&mut clipboard, PHRASE, || {});
        assert_eq!(clipboard.freed, [0]);
    }

    #[test]
    fn if_it_cannot_be_emptied_nothing_is_put_in_it() {
        let mut clipboard = Fake { refuse_empty: true, ..Fake::holding("before") };
        assert_eq!(put_secret(&mut clipboard, PHRASE, || {}), Outcome::Failed);
        assert_eq!(clipboard.text.as_deref(), Some("before"));
        assert!(clipboard.blocks.is_empty());
        assert!(!clipboard.open);
    }

    #[test]
    fn copying_waits_while_another_program_holds_the_clipboard_then_gives_up() {
        let mut clipboard = Fake { busy: 2, ..Fake::default() };
        let mut pauses = 0;
        assert_eq!(put_secret(&mut clipboard, PHRASE, || pauses += 1), Outcome::Copied);
        assert_eq!((clipboard.opens, pauses), (3, 2));

        let mut clipboard = Fake { busy: u32::MAX, ..Fake::holding("before") };
        assert_eq!(put_secret(&mut clipboard, PHRASE, || {}), Outcome::Busy);
        assert_eq!(clipboard.opens, COPY_TRIES, "fewer tries than the wipe: it runs on the window's thread");
        assert_eq!(clipboard.text.as_deref(), Some("before"));
        assert!(clipboard.blocks.is_empty());
    }

    #[test]
    fn what_was_copied_is_what_the_wipe_recognises() {
        let mut clipboard = Fake::default();
        put_secret(&mut clipboard, PHRASE, || {});
        assert_eq!(wipe_if_holds(&mut clipboard, &fingerprint(PHRASE), || true, || {}), Outcome::Wiped);
        assert!(clipboard.placed.is_empty());
    }

    #[test]
    fn still_holding_the_phrase_it_is_emptied_and_closed() {
        let mut clipboard = Fake::holding(PHRASE);
        assert_eq!(wipe_if_holds(&mut clipboard, &fingerprint(PHRASE), || true, || {}), Outcome::Wiped);
        assert!(clipboard.emptied);
        assert!(!clipboard.open);
    }

    #[test]
    fn a_line_break_turned_into_crlf_by_the_clipboard_is_still_the_phrase() {
        let mut clipboard = Fake::holding("one two\r\nthree");
        assert_eq!(wipe_if_holds(&mut clipboard, &fingerprint("one two\nthree"), || true, || {}), Outcome::Wiped);
    }

    #[test]
    fn something_else_copied_since_is_left_alone() {
        for other in [Some("my address"), Some(""), Some(&PHRASE[..PHRASE.len() - 1]), None] {
            let mut clipboard = Fake { text: other.map(Into::into), ..Fake::default() };
            let outcome = wipe_if_holds(&mut clipboard, &fingerprint(PHRASE), || true, || {});
            assert_eq!(outcome, Outcome::Changed, "{other:?}");
            assert!(!clipboard.emptied);
            assert_eq!(clipboard.text.as_deref(), other);
            assert!(!clipboard.open);
        }
    }

    #[test]
    fn held_open_by_another_program_it_tries_again_and_then_gives_up() {
        let mut clipboard = Fake { busy: 3, ..Fake::holding(PHRASE) };
        let mut pauses = 0;
        assert_eq!(wipe_if_holds(&mut clipboard, &fingerprint(PHRASE), || true, || pauses += 1), Outcome::Wiped);
        assert_eq!((clipboard.opens, pauses), (4, 3));

        let mut clipboard = Fake { busy: u32::MAX, ..Fake::holding(PHRASE) };
        let mut pauses = 0;
        assert_eq!(wipe_if_holds(&mut clipboard, &fingerprint(PHRASE), || true, || pauses += 1), Outcome::Busy);
        assert_eq!((clipboard.opens, pauses), (OPEN_TRIES, OPEN_TRIES - 1));
        assert!(!clipboard.emptied);
    }

    #[test]
    fn if_the_system_does_not_empty_it_it_says_so_and_still_closes() {
        let mut clipboard = Fake { refuse_empty: true, ..Fake::holding(PHRASE) };
        assert_eq!(wipe_if_holds(&mut clipboard, &fingerprint(PHRASE), || true, || {}), Outcome::Failed);
        assert!(!clipboard.open);
    }

    #[test]
    fn the_timer_wipes_once_and_only_if_still_due() {
        let (mut pending, generation) = armed(PHRASE);
        assert_eq!(pending.take_due(generation).as_deref(), Some(&*fingerprint(PHRASE)));
        assert!(pending.take_due(generation).is_none(), "only once");
    }

    #[test]
    fn another_copy_cancels_the_wipe() {
        let (mut pending, generation) = armed(PHRASE);
        pending.cancel();
        assert!(pending.target.is_none(), "the fingerprint is forgotten at once");
        assert!(pending.take_due(generation).is_none());
    }

    #[test]
    fn copying_the_phrase_again_starts_the_count_again() {
        let (mut pending, first) = armed(PHRASE);
        let second = pending.arm(PHRASE);
        assert!(pending.take_due(first).is_none(), "the first timer does nothing");
        assert!(pending.take_due(second).is_some());
    }

    #[test]
    fn a_wipe_superseded_while_it_waits_for_the_clipboard_leaves_the_new_copy_alone() {
        // The timer woke near the 30 seconds and waits while another program holds the clipboard. Meanwhile the phrase
        // is copied again (`copy_and_arm` starts a new generation before opening the clipboard).
        let pending = Mutex::new(Pending::new());
        let generation = pending.lock().unwrap().arm(PHRASE);
        let target = pending.lock().unwrap().take_due(generation).unwrap();
        let mut clipboard = Fake { busy: 1, ..Fake::holding(PHRASE) };
        let still_due = || pending.lock().unwrap().generation == generation;
        let copied_again = || pending.lock().unwrap().cancel();
        assert_eq!(wipe_if_holds(&mut clipboard, &target, still_due, copied_again), Outcome::Superseded);
        assert_eq!(clipboard.text.as_deref(), Some(PHRASE));
        assert!(!clipboard.emptied && !clipboard.open);
    }

    #[test]
    fn the_fingerprint_of_the_clipboard_text_is_taken_from_utf16_as_it_is() {
        for text in [PHRASE, "a\r\nb ñ 🌙", ""] {
            let units: Vec<u16> = text.encode_utf16().collect();
            assert_eq!(*fingerprint_utf16(&units), *fingerprint(text), "{text:?}");
        }
        assert_eq!(*fingerprint_utf16(&[0xD800, 0x61]), *fingerprint("\u{FFFD}a"), "a lone surrogate");
    }

    #[test]
    fn wiped_at_exit_the_timer_then_finds_nothing_to_do() {
        let (mut pending, generation) = armed(PHRASE);
        assert!(pending.take_now().is_some());
        assert!(pending.take_due(generation).is_none());
        assert!(pending.take_now().is_none(), "only once");
    }

    #[test]
    fn the_shared_wipe_fires_cancels_and_wipes_at_exit() {
        // Through the shared `PENDING`, as the real timer and the real exit: the only test that touches it.
        let generation = pending().arm(PHRASE);
        cancel();
        let mut clipboard = Fake::holding(PHRASE);
        assert_eq!(fire(generation, &mut clipboard, || {}), None);
        assert_eq!(wipe_now(&mut clipboard, || {}), None, "cancelled: nothing at exit either");
        assert_eq!(clipboard.opens, 0, "the clipboard is not even opened");

        let generation = pending().arm(PHRASE);
        assert_eq!(fire(generation, &mut clipboard, || {}), Some(Outcome::Wiped));
        assert_eq!(fire(generation, &mut clipboard, || {}), None);

        // Closing before the 30 seconds: wiped then, and the timer later does nothing.
        let mut clipboard = Fake::holding(PHRASE);
        let generation = pending().arm(PHRASE);
        assert_eq!(wipe_now(&mut clipboard, || {}), Some(Outcome::Wiped));
        assert!(clipboard.text.is_none());
        assert_eq!(fire(generation, &mut clipboard, || {}), None);

        // Something else copied since: left alone at exit.
        let mut clipboard = Fake::holding("my address");
        pending().arm(PHRASE);
        assert_eq!(wipe_now(&mut clipboard, || {}), Some(Outcome::Changed));
        assert_eq!(clipboard.text.as_deref(), Some("my address"));

        // Nothing copied: nothing to do, the clipboard is not opened.
        let mut clipboard = Fake::holding(PHRASE);
        assert_eq!(wipe_now(&mut clipboard, || {}), None);
        assert_eq!(clipboard.opens, 0);

        // The phrase copied again near the 30 seconds, after the first timer woke but before it got the clipboard: the
        // new copy stays, and its own timer wipes it later.
        let first = pending().arm(PHRASE);
        let target = pending().take_due(first).unwrap();
        let mut clipboard = Fake::default();
        let second = copy_and_arm(&mut clipboard, PHRASE, || {}).unwrap();
        assert_eq!(wipe_if_holds(&mut clipboard, &target, || current(first), || {}), Outcome::Superseded);
        assert_eq!(clipboard.text.as_deref(), Some(PHRASE));
        assert_eq!(fire(second, &mut clipboard, || {}), Some(Outcome::Wiped));

        // A copy that fails arms nothing.
        let mut clipboard = Fake { refuse_set: Some(CF_UNICODETEXT), ..Fake::default() };
        assert_eq!(copy_and_arm(&mut clipboard, PHRASE, || {}), Err(Outcome::Failed));
        assert_eq!(wipe_now(&mut clipboard, || {}), None);
    }

    #[test]
    fn the_fingerprint_ignores_carriage_returns_only() {
        assert_eq!(*fingerprint("a\r\nb"), *fingerprint("a\nb"));
        assert_ne!(*fingerprint("a b"), *fingerprint("a  b"));
        assert_ne!(*fingerprint("a b"), *fingerprint("a b "));
        let expected: [u8; 32] = Sha256::digest(PHRASE.as_bytes()).into();
        assert_eq!(*fingerprint(PHRASE), expected);
    }
}
