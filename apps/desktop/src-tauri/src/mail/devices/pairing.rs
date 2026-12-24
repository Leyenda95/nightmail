//! Pairing: a new device of the profile gets the whole history from one that has it, with
//! both on. The new one already has the 24 words: what is agreed here is that the two devices in front of the user are
//! the two that talk, and a secret only they have.
//!
//! The steps travel as events of the profile's channel (`super::DeviceEvent::Pair`), which anyone with the 24 words can
//! read and write: someone who stole them could answer too. So nothing is trusted until the user has seen the same
//! code on both screens:
//!
//! 1. `Ask` (new): a commitment to its key and a random number, without showing them.
//! 2. `Offer` (old): its key and a random number.
//! 3. `Reveal` (new): what it had committed to. Both work out the code, six digits of a hash of it all. Whoever stands
//!    between them had to choose before knowing the other's number: one guess in a million, and a wrong one is seen.
//! 4. Each user presses «Coinciden», and each device tells the other (`Confirmed`), so that each screen can say it waits
//!    for the other one. The old one puts the backpack on the server, sealed also with the secret
//!    (`crate::pack::PackKey`), and says which (`Ready`). The new one opens it, deletes it and says so (`Done`).
//!
//! Only the new device starts it, by the user's hand. Any other device of the profile that is on answers by itself
//! (`super::ProfileSync`), and its user only sees the code once there is one: answering shows nothing to whoever asked
//! but a code that the user of the answering device still has to see on both screens and confirm.
//!
//! Kept only in memory: a lock or an exit ends it, and it starts again.

use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

use crate::crypto::random_bytes;
use crate::sds::SenderId;

/// Seconds a pairing lasts at most, and a step that arrives later counts for nothing.
pub const LIFE: i64 = 30 * 60;
/// Seconds a device that answered waits for the new one to go on: the new one goes on in its next round, so nothing
/// after this long is a pairing still under way (another device's offer was taken, or it gave up).
pub const ANSWER_WAIT: i64 = 3 * 60;
/// Asks the old device takes in one pairing: the first, and one more of the same device that gave it up. Each one
/// draws another number, so each is one more guess for whoever stands between them.
pub const MAX_ASKS: u8 = 2;

/// Which of the two this device is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, ts_rs::TS)]
#[serde(rename_all = "lowercase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum PairRole {
    /// The one that gets the history.
    New,
    /// The one that has it.
    Old,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Step {
    Ask { commitment: [u8; 32] },
    Offer { key: [u8; 32], number: [u8; 32] },
    Reveal { to: SenderId, key: [u8; 32], number: [u8; 32] },
    Ready { upload: [u8; 16] },
    Done,
    Cancel,
    /// Its user said the codes are the same.
    Confirmed,
}

impl Step {
    /// For the log: never what it carries.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Ask { .. } => "ask",
            Self::Offer { .. } => "offer",
            Self::Reveal { .. } => "reveal",
            Self::Ready { .. } => "ready",
            Self::Done => "done",
            Self::Cancel => "cancel",
            Self::Confirmed => "confirmed",
        }
    }
}

/// One step of the pairing `id`, sent at `at` (its sender's clock).
#[derive(Clone, PartialEq, Eq)]
pub struct PairMessage {
    pub id: [u8; 16],
    pub at: i64,
    pub step: Step,
}

impl PairMessage {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.id);
        out.extend_from_slice(&self.at.to_be_bytes());
        match &self.step {
            Step::Ask { commitment } => {
                out.push(1);
                out.extend_from_slice(commitment);
            }
            Step::Offer { key, number } => {
                out.push(2);
                out.extend_from_slice(key);
                out.extend_from_slice(number);
            }
            Step::Reveal { to, key, number } => {
                out.push(3);
                out.extend_from_slice(to);
                out.extend_from_slice(key);
                out.extend_from_slice(number);
            }
            Step::Ready { upload } => {
                out.push(4);
                out.extend_from_slice(upload);
            }
            Step::Done => out.push(5),
            Step::Cancel => out.push(6),
            Step::Confirmed => out.push(7),
        }
    }

    pub(super) fn decode(r: &mut super::Reader<'_>) -> Option<Self> {
        let (id, at) = (r.array()?, i64::from_be_bytes(r.array()?));
        let step = match r.byte()? {
            1 => Step::Ask { commitment: r.array()? },
            2 => Step::Offer { key: r.array()?, number: r.array()? },
            3 => Step::Reveal { to: r.array()?, key: r.array()?, number: r.array()? },
            4 => Step::Ready { upload: r.array()? },
            5 => Step::Done,
            6 => Step::Cancel,
            7 => Step::Confirmed,
            _ => return None,
        };
        Some(Self { id, at, step })
    }

    /// Whether it is of now: not one read days later, when the device was turned on.
    pub fn fresh(&self, now: i64) -> bool {
        now.saturating_sub(self.at).abs() <= LIFE
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// For the other device to answer.
    Waiting,
    /// The user compares this code with the other screen's.
    Compare(String),
    /// The user said it is the same here: the history goes, or is waited for (see [`Pairing::peer_confirmed`] and
    /// [`Pairing::uploaded`]).
    Copying,
    Done,
    /// The user of the other device cancelled, or said the codes differ.
    Cancelled,
    /// It took too long, or the other device did not do as it had to.
    Failed,
}

/// What the app has to do now, once.
pub enum PairWork {
    /// Put the history on the server sealed with this secret, then [`Pairing::ready`].
    Send { secret: Zeroizing<[u8; 32]> },
    /// Bring it, join it and delete it, then [`Pairing::finished`].
    Fetch { secret: Zeroizing<[u8; 32]>, upload: String },
}

pub struct Pairing {
    role: PairRole,
    me: SenderId,
    id: [u8; 16],
    started: i64,
    secret: StaticSecret,
    number: [u8; 32],
    /// The old device: what the new one committed to.
    commitment: [u8; 32],
    peer: Option<SenderId>,
    shared: Option<Zeroizing<[u8; 32]>>,
    upload: Option<[u8; 16]>,
    phase: Phase,
    work_given: bool,
    /// The other device's user said the codes are the same.
    peer_confirmed: bool,
    /// The old device: when it answered the first ask it took.
    answered: i64,
    /// The old device: asks taken ([`MAX_ASKS`]).
    asks: u8,
}

fn commitment(id: &[u8; 16], key: &[u8; 32], number: &[u8; 32]) -> [u8; 32] {
    let hash = Sha256::new().chain_update(b"nightmail/pair/commitment/v1").chain_update(id).chain_update(key);
    hash.chain_update(number).finalize().into()
}

impl Pairing {
    /// Starts it here. The new device says so to the others at once.
    pub fn start(role: PairRole, me: SenderId, now: i64) -> (Self, Option<Step>) {
        let id = random_bytes();
        let secret = StaticSecret::from(random_bytes::<32>());
        let number = random_bytes();
        let commitment = commitment(&id, &PublicKey::from(&secret).to_bytes(), &number);
        let pairing = Self {
            role,
            me,
            id,
            started: now,
            secret,
            number,
            commitment,
            peer: None,
            shared: None,
            upload: None,
            phase: Phase::Waiting,
            work_given: false,
            peer_confirmed: false,
            answered: now,
            asks: 0,
        };
        let ask = (role == PairRole::New).then_some(Step::Ask { commitment });
        (pairing, ask)
    }

    /// Whether `message` is of this pairing: a step of another one (an earlier try) changes nothing here.
    pub fn owns(&self, message: &PairMessage) -> bool {
        message.id == self.id
    }

    pub fn role(&self) -> PairRole {
        self.role
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    pub fn message(&self, step: Step, now: i64) -> PairMessage {
        PairMessage { id: self.id, at: now, step }
    }

    /// The old device: it failed because the same device asked too many times ([`MAX_ASKS`]).
    pub fn asked_too_often(&self) -> bool {
        self.role == PairRole::Old && self.phase == Phase::Failed && self.asks >= MAX_ASKS
    }

    /// Nothing more will happen.
    pub fn over(&self) -> bool {
        matches!(self.phase, Phase::Done | Phase::Cancelled | Phase::Failed)
    }

    /// Both devices worked out the code: before that, the user of a device that answered by itself was shown nothing.
    pub fn compared(&self) -> bool {
        self.shared.is_some()
    }

    /// The other device's user said the codes are the same (the old one also says so by its `Ready`).
    pub fn peer_confirmed(&self) -> bool {
        self.peer_confirmed
    }

    /// The history is on the server: the old device put it there, or the new one was told so.
    pub fn uploaded(&self) -> bool {
        self.upload.is_some()
    }

    pub fn expire(&mut self, now: i64) {
        let since = |at: i64| now.saturating_sub(at).abs();
        // Once copying, as long as it takes: a large history over Tor may need hours.
        if matches!(self.phase, Phase::Waiting | Phase::Compare(_)) && since(self.started) > LIFE {
            self.phase = Phase::Failed;
        }
        let answered = self.role == PairRole::Old && self.peer.is_some() && self.phase == Phase::Waiting;
        if answered && since(self.answered) > ANSWER_WAIT {
            self.phase = Phase::Failed;
        }
    }

    fn public(&self) -> [u8; 32] {
        PublicKey::from(&self.secret).to_bytes()
    }

    /// Both have each other's key and number: the code to compare and the secret. `false` if the key is not one.
    fn agree(&mut self, key: &[u8; 32], number: &[u8; 32]) -> bool {
        let shared = self.secret.diffie_hellman(&PublicKey::from(*key));
        if !shared.was_contributory() {
            return false;
        }
        let mine = [self.public(), self.number].concat();
        let theirs = [*key, *number].concat();
        // The new device's always first.
        let (new, old) = if self.role == PairRole::New { (mine, theirs) } else { (theirs, mine) };
        let all = [&self.id[..], &new, &old].concat();
        let hash = Sha256::new().chain_update(b"nightmail/pair/code/v1").chain_update(&all).finalize();
        let code = u64::from_be_bytes(hash[..8].try_into().expect("8 bytes")) % 1_000_000;
        let mut secret = Zeroizing::new([0u8; 32]);
        Hkdf::<Sha256>::new(Some(&all), shared.as_bytes())
            .expand(b"nightmail/pair/secret/v1", secret.as_mut())
            .expect("32 bytes");
        self.shared = Some(secret);
        self.phase = Phase::Compare(format!("{code:06}"));
        true
    }

    /// A step of another device of the profile. What to answer, if anything.
    pub fn receive(&mut self, from: SenderId, message: &PairMessage, now: i64) -> Option<Step> {
        if self.over() || !message.fresh(now) && !matches!(self.phase, Phase::Copying) {
            return None;
        }
        // The old device takes the first that asks; everything else is of this pairing or of no interest. The same one
        // asking anew gave up the pairing before (nobody answered it yet, so it told nobody).
        if let (PairRole::Old, Phase::Waiting, Step::Ask { commitment }) = (self.role, &self.phase, &message.step)
            && (self.peer.is_none() || self.peer == Some(from) && message.id != self.id)
        {
            if self.peer.is_some() {
                if self.asks >= MAX_ASKS {
                    self.phase = Phase::Failed;
                    return None;
                }
                // Never the number it was already told: it could choose its own to make the code it wants.
                (self.secret, self.number) = (StaticSecret::from(random_bytes::<32>()), random_bytes());
            } else {
                self.answered = now;
            }
            self.asks += 1;
            (self.id, self.peer, self.commitment) = (message.id, Some(from), *commitment);
            return Some(Step::Offer { key: self.public(), number: self.number });
        }
        if message.id != self.id {
            return None;
        }
        match (self.role, &message.step) {
            (PairRole::New, Step::Offer { key, number }) if self.peer.is_none() => {
                if !self.agree(key, number) {
                    self.phase = Phase::Failed;
                    return Some(Step::Cancel);
                }
                self.peer = Some(from);
                Some(Step::Reveal { to: from, key: self.public(), number: self.number })
            }
            (PairRole::Old, Step::Reveal { to, key, number }) if self.peer == Some(from) && self.phase == Phase::Waiting => {
                if *to != self.me {
                    // It took another device's offer: this one goes on waiting for nobody.
                    self.phase = Phase::Cancelled;
                    return None;
                }
                if commitment(&self.id, key, number) != self.commitment || !self.agree(key, number) {
                    self.phase = Phase::Failed;
                    return Some(Step::Cancel);
                }
                None
            }
            (PairRole::New, Step::Ready { upload }) if self.peer == Some(from) => {
                (self.upload, self.peer_confirmed) = (Some(*upload), true);
                None
            }
            (_, Step::Confirmed) if self.peer == Some(from) => {
                self.peer_confirmed = true;
                None
            }
            (PairRole::Old, Step::Done) if self.peer == Some(from) && self.phase == Phase::Copying => {
                self.phase = Phase::Done;
                None
            }
            (_, Step::Cancel) if self.peer == Some(from) => {
                self.phase = Phase::Cancelled;
                None
            }
            _ => None,
        }
    }

    /// The user says the codes are the same: what to tell the other device, `None` if there was nothing to compare.
    pub fn confirm(&mut self) -> Option<Step> {
        let comparing = matches!(self.phase, Phase::Compare(_));
        if comparing {
            self.phase = Phase::Copying;
        }
        comparing.then_some(Step::Confirmed)
    }

    /// The user cancels, or says they differ.
    pub fn cancel(&mut self) -> Option<Step> {
        if self.over() {
            return None;
        }
        self.phase = Phase::Cancelled;
        // The new device's ask may have been answered already by devices it has not heard yet: they all stop. An old
        // one with nobody there yet tells nobody.
        (self.role == PairRole::New || self.peer.is_some()).then_some(Step::Cancel)
    }

    /// What there is to do now; each thing is given once.
    pub fn work(&mut self) -> Option<PairWork> {
        if self.phase != Phase::Copying || self.work_given {
            return None;
        }
        let secret = self.shared.clone()?;
        let work = match self.role {
            PairRole::Old => PairWork::Send { secret },
            PairRole::New => PairWork::Fetch { secret, upload: hex::encode(self.upload?) },
        };
        self.work_given = true;
        Some(work)
    }

    /// The history is on the server.
    pub fn ready(&mut self, upload: [u8; 16]) -> Option<Step> {
        let going = self.role == PairRole::Old && self.phase == Phase::Copying;
        if going {
            self.upload = Some(upload);
        }
        going.then_some(Step::Ready { upload })
    }

    /// The new device has it whole, or could not.
    pub fn finished(&mut self, whole: bool) -> Option<Step> {
        if self.over() {
            return None;
        }
        self.phase = if whole { Phase::Done } else { Phase::Failed };
        Some(if whole { Step::Done } else { Step::Cancel })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEW: SenderId = [1; 16];
    const OLD: SenderId = [2; 16];
    const THIEF: SenderId = [3; 16];
    const NOW: i64 = 1_900_000_000;

    fn code(p: &Pairing) -> String {
        let Phase::Compare(code) = p.phase() else { panic!("{:?}", p.phase()) };
        code.clone()
    }

    /// `to` takes `step` of `from`.
    fn pass(from: (&Pairing, SenderId), step: Option<Step>, to: &mut Pairing) -> Option<Step> {
        to.receive(from.1, &from.0.message(step.expect("a step"), NOW), NOW)
    }

    fn compared() -> (Pairing, Pairing) {
        let (mut new, ask) = Pairing::start(PairRole::New, NEW, NOW);
        let (mut old, none) = Pairing::start(PairRole::Old, OLD, NOW);
        assert!(none.is_none());
        let offer = pass((&new, NEW), ask, &mut old);
        let reveal = pass((&old, OLD), offer, &mut new);
        assert!(pass((&new, NEW), reveal, &mut old).is_none());
        (new, old)
    }

    #[test]
    fn both_show_one_code_and_nothing_moves_until_each_user_says_so() {
        let (mut new, mut old) = compared();
        assert_eq!(code(&new), code(&old));
        assert_eq!(code(&new).len(), 6);
        assert!(new.work().is_none() && old.work().is_none());
        let confirmed = old.confirm();
        assert!(confirmed.is_some() && old.confirm().is_none());
        assert!(!new.peer_confirmed());
        pass((&old, OLD), confirmed, &mut new);
        assert!(new.peer_confirmed() && !new.uploaded(), "told, and nothing is on the server yet");
        let Some(PairWork::Send { secret }) = old.work() else { panic!() };
        assert!(old.work().is_none(), "once");
        assert!(!old.uploaded());
        let ready = old.ready([7; 16]);
        assert!(old.uploaded() && !old.peer_confirmed());
        assert!(pass((&old, OLD), ready, &mut new).is_none());
        assert!(new.uploaded());
        assert!(new.work().is_none(), "its own user has not said so yet");
        let confirmed = new.confirm();
        pass((&new, NEW), confirmed, &mut old);
        assert!(old.peer_confirmed());
        let Some(PairWork::Fetch { secret: theirs, upload }) = new.work() else { panic!() };
        assert_eq!((secret, upload), (theirs, hex::encode([7; 16])));
        let done = new.finished(true);
        pass((&new, NEW), done, &mut old);
        assert_eq!((new.phase(), old.phase()), (&Phase::Done, &Phase::Done));
    }

    #[test]
    fn one_who_stands_between_shows_another_code() {
        // The thief has the words: it answers the new device itself, and asks the old one as if it were new.
        let (mut new, ask) = Pairing::start(PairRole::New, NEW, NOW);
        let (mut old, _) = Pairing::start(PairRole::Old, OLD, NOW);
        let (mut to_new, _) = Pairing::start(PairRole::Old, THIEF, NOW);
        let (mut to_old, false_ask) = Pairing::start(PairRole::New, THIEF, NOW);
        let offer = pass((&to_old, THIEF), false_ask, &mut old);
        let reveal = pass((&old, OLD), offer, &mut to_old);
        pass((&to_old, THIEF), reveal, &mut old);
        let offer = pass((&new, NEW), ask, &mut to_new);
        let reveal = pass((&to_new, THIEF), offer, &mut new);
        pass((&new, NEW), reveal, &mut to_new);
        assert_ne!(code(&new), code(&old));
        // Nor can it change what it committed to once it knows the other's number.
        let (mut old, _) = Pairing::start(PairRole::Old, OLD, NOW);
        let (thief, ask) = Pairing::start(PairRole::New, THIEF, NOW);
        pass((&thief, THIEF), ask, &mut old);
        let other = Step::Reveal { to: OLD, key: thief.public(), number: [0; 32] };
        assert!(matches!(pass((&thief, THIEF), Some(other), &mut old), Some(Step::Cancel)));
        assert_eq!(old.phase(), &Phase::Failed);
    }

    #[test]
    fn others_old_steps_and_odd_keys_change_nothing() {
        let (mut new, mut old) = compared();
        // Of another device, or of another pairing.
        let cancel = new.message(Step::Cancel, NOW);
        assert!(old.receive(THIEF, &cancel, NOW).is_none());
        let other = PairMessage { id: [9; 16], ..cancel.clone() };
        old.receive(NEW, &other, NOW);
        assert!(matches!(old.phase(), Phase::Compare(_)));
        old.receive(NEW, &cancel, NOW);
        assert_eq!(old.phase(), &Phase::Cancelled);
        assert!(old.confirm().is_none());
        new.expire(NOW + LIFE);
        assert!(!new.over());
        new.expire(NOW + LIFE + 1);
        assert_eq!(new.phase(), &Phase::Failed);
        // An ask of yesterday, and a key that gives no secret.
        let (asking, ask) = Pairing::start(PairRole::New, NEW, NOW);
        let (mut old, _) = Pairing::start(PairRole::Old, OLD, NOW + 86_400);
        assert!(old.receive(NEW, &asking.message(ask.unwrap(), NOW), NOW + 86_400).is_none());
        let (mut new, _) = Pairing::start(PairRole::New, NEW, NOW);
        let offer = new.message(Step::Offer { key: [0; 32], number: [1; 32] }, NOW);
        assert!(matches!(new.receive(OLD, &offer, NOW), Some(Step::Cancel)));
        // Two old devices: the one whose offer was not taken stops.
        let (mut second, _) = Pairing::start(PairRole::Old, THIEF, NOW);
        let (new, ask) = Pairing::start(PairRole::New, NEW, NOW);
        second.receive(NEW, &new.message(ask.unwrap(), NOW), NOW);
        let reveal = Step::Reveal { to: OLD, key: new.public(), number: new.number };
        second.receive(NEW, &new.message(reveal, NOW), NOW);
        assert_eq!(second.phase(), &Phase::Cancelled);
    }

    #[test]
    fn a_new_device_that_starts_again_is_answered_again_with_another_number() {
        let (first, ask) = Pairing::start(PairRole::New, NEW, NOW);
        let (mut old, _) = Pairing::start(PairRole::Old, OLD, NOW);
        let Some(Step::Offer { key: key_1, number: number_1 }) = pass((&first, NEW), ask.clone(), &mut old) else { panic!() };
        assert!(pass((&first, NEW), ask, &mut old).is_none(), "the same one twice");
        let (mut again, ask) = Pairing::start(PairRole::New, NEW, NOW);
        let (other, other_ask) = Pairing::start(PairRole::New, THIEF, NOW);
        assert!(pass((&other, THIEF), other_ask, &mut old).is_none(), "another device does not take its place");
        let offer = pass((&again, NEW), ask, &mut old);
        let Some(Step::Offer { key, number }) = &offer else { panic!() };
        assert!(*key != key_1 && *number != number_1);
        let reveal = pass((&old, OLD), offer, &mut again);
        pass((&again, NEW), reveal, &mut old);
        assert_eq!(code(&again), code(&old));
    }

    /// Each ask again draws another number, so only one more is taken, and the wait is not drawn out.
    #[test]
    fn a_device_that_asks_again_and_again_gets_one_more_number_and_no_more_time() {
        let (mut old, _) = Pairing::start(PairRole::Old, OLD, NOW);
        let (first, ask) = Pairing::start(PairRole::New, NEW, NOW);
        assert!(pass((&first, NEW), ask, &mut old).is_some());
        let later = NOW + ANSWER_WAIT / 2;
        let (again, ask) = Pairing::start(PairRole::New, NEW, later);
        assert!(old.receive(NEW, &again.message(ask.unwrap(), later), later).is_some(), "once more");
        old.expire(NOW + ANSWER_WAIT + 1);
        assert_eq!(old.phase(), &Phase::Failed, "the wait counts from the first ask");
        let (mut old, _) = Pairing::start(PairRole::Old, OLD, NOW);
        for n in 0..MAX_ASKS {
            let (asking, ask) = Pairing::start(PairRole::New, NEW, NOW);
            assert!(pass((&asking, NEW), ask, &mut old).is_some(), "ask {n}");
        }
        let (asking, ask) = Pairing::start(PairRole::New, NEW, NOW);
        assert!(pass((&asking, NEW), ask, &mut old).is_none());
        assert!(old.asked_too_often() && old.over());
    }

    #[test]
    fn an_answer_nobody_goes_on_with_ends_soon_and_a_new_device_that_gives_up_tells_whoever_answered() {
        let (new, ask) = Pairing::start(PairRole::New, NEW, NOW);
        let (mut old, _) = Pairing::start(PairRole::Old, OLD, NOW);
        assert!(pass((&new, NEW), ask.clone(), &mut old).is_some());
        assert!(!old.compared());
        old.expire(NOW + ANSWER_WAIT);
        assert_eq!(old.phase(), &Phase::Waiting);
        old.expire(NOW + ANSWER_WAIT + 1);
        assert_eq!(old.phase(), &Phase::Failed);
        // Nobody answered it yet as far as it knows, and still it says it gives up.
        let (mut new, ask) = Pairing::start(PairRole::New, NEW, NOW);
        let (mut old, _) = Pairing::start(PairRole::Old, OLD, NOW);
        pass((&new, NEW), ask, &mut old);
        let cancel = new.cancel();
        assert!(matches!(cancel, Some(Step::Cancel)));
        pass((&new, NEW), cancel, &mut old);
        assert_eq!(old.phase(), &Phase::Cancelled);
        // One waiting for an ask that never came tells nobody.
        let (mut waiting, _) = Pairing::start(PairRole::Old, OLD, NOW);
        assert!(waiting.cancel().is_none());
    }

    #[test]
    fn steps_travel_whole() {
        let steps = [
            Step::Ask { commitment: [1; 32] },
            Step::Offer { key: [2; 32], number: [3; 32] },
            Step::Reveal { to: OLD, key: [4; 32], number: [5; 32] },
            Step::Ready { upload: [6; 16] },
            Step::Done,
            Step::Cancel,
            Step::Confirmed,
        ];
        for step in steps {
            let message = PairMessage { id: [8; 16], at: NOW, step };
            let mut bytes = Vec::new();
            message.encode(&mut bytes);
            let mut reader = super::super::Reader(&bytes);
            assert!(PairMessage::decode(&mut reader) == Some(message) && reader.0.is_empty());
            assert!(PairMessage::decode(&mut super::super::Reader(&bytes[..bytes.len() - 1])).is_none());
        }
    }
}
