//! The drawer: what the server keeps of the mail nobody downloaded in a week (the server's side, and the format, are in
//! `apps/server/src/mailbox/drawer.ts`; only with its own switch on, and a server without it never mentions one).
//!
//! The mail is no longer in the list: it waits in a run of sealed tranches of one length, with each message's id, date
//! and marks inside. [`Unpacker`] cuts the messages out of the opened tranches; [`super::sync`] downloads them, keeps
//! each message as if it had come by the list (so one already here is not stored again) and confirms.
//!
//! A tranche is gone through once every message with a piece in it is. One that does not open, or that holds a message
//! this app could not read, is never confirmed: it stays on the server until its time is over.

use super::client::ListedMessage;
use crate::envelope::MAX_ENVELOPE_LENGTH;

const VERSION: u8 = 1;
const HEADER_LENGTH: usize = 9;
/// No message begins in this tranche.
const NO_FIRST: u32 = u32::MAX;
const FRAME_HEADER_LENGTH: usize = 29;
const ENVELOPE_HEADER_LENGTH: usize = 62;
const SMTP: u8 = 1;
const READ_SAID: u8 = 2;
const READ: u8 = 4;

/// A message of the drawer, as the list would have told of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrawerMail {
    pub listed: ListedMessage,
    pub envelope: Vec<u8>,
    /// The tranches it has a piece in.
    pub tranches: Vec<String>,
}

/// What one more tranche gave.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Fed {
    /// The messages now whole.
    pub mails: Vec<DrawerMail>,
    /// Tranches with a piece of a message that cannot be put together.
    pub lost: Vec<String>,
    /// Tranches with nothing left to come.
    pub closed: Vec<String>,
}

/// Cuts the messages out of the tranches, fed in order.
#[derive(Default)]
pub struct Unpacker {
    /// The message still open, from its start.
    open: Vec<u8>,
    /// The tranches it has a piece in so far.
    across: Vec<String>,
}

/// The first message's start and the data of an opened tranche.
fn parse(plain: &[u8]) -> Option<(Option<usize>, &[u8])> {
    let (header, data) = plain.split_at_checked(HEADER_LENGTH)?;
    let number = |at: usize| u32::from_be_bytes(header[at..at + 4].try_into().expect("4 bytes"));
    let data = data.get(..number(5) as usize)?;
    let first = match number(1) {
        NO_FIRST => None,
        first if (first as usize) < data.len() => Some(first as usize),
        _ => return None,
    };
    (header[0] == VERSION && !data.is_empty()).then_some((first, data))
}

/// The whole length of the message that begins at `bytes`; `None` until its header is here, an error if no message
/// can have it.
fn frame_length(bytes: &[u8]) -> Result<Option<usize>, ()> {
    let Some(length) = bytes.get(25..FRAME_HEADER_LENGTH) else { return Ok(None) };
    let length = u32::from_be_bytes(length.try_into().expect("4 bytes")) as usize;
    let bucket = length.checked_sub(ENVELOPE_HEADER_LENGTH).ok_or(())?;
    let valid = bucket.is_power_of_two() && bucket >= 4096 && length <= MAX_ENVELOPE_LENGTH;
    if valid { Ok(Some(FRAME_HEADER_LENGTH + length)) } else { Err(()) }
}

fn read_frame(frame: &[u8], tranches: Vec<String>) -> DrawerMail {
    let envelope = frame[FRAME_HEADER_LENGTH..].to_vec();
    let marks = frame[24];
    let received_at = u64::from_be_bytes(frame[16..24].try_into().expect("8 bytes"));
    DrawerMail {
        listed: ListedMessage {
            id: hex::encode(&frame[..16]),
            size: u32::try_from(envelope.len() - ENVELOPE_HEADER_LENGTH).unwrap_or(u32::MAX),
            received_at: i64::try_from(received_at).unwrap_or(i64::MAX),
            read: (marks & READ_SAID != 0).then_some(marks & READ != 0),
            origin: (marks & SMTP != 0).then(|| "smtp".to_owned()),
        },
        envelope,
        tranches,
    }
}

impl Unpacker {
    /// The next tranche, opened (`None`: it does not open). `after_whole`: the one before it in the drawer was gone
    /// through some other time and all its mail is kept, so if this one begins with the end of a message, that message
    /// is kept too.
    pub fn feed(&mut self, id: &str, after_whole: bool, plain: Option<&[u8]>) -> Fed {
        let mut fed = Fed::default();
        let Some((first, data)) = plain.and_then(parse) else {
            self.give_up(&mut fed);
            fed.lost.push(id.to_owned());
            fed.closed.push(id.to_owned());
            return fed;
        };
        let before = self.open.len();
        self.open.extend_from_slice(data);
        // The open message goes on here only if it ends where this tranche says the next one starts. If not, a tranche
        // between the two is missing.
        if before > 0 {
            let fits = match (frame_length(&self.open), first) {
                (Ok(Some(end)), Some(first)) => end == before + first,
                (Ok(Some(end)), None) => end >= self.open.len(),
                (Ok(None), first) => first.is_none(),
                (Err(()), _) => false,
            };
            if !fits {
                self.give_up(&mut fed);
                self.open.extend_from_slice(data);
            }
        }
        let mut at = 0;
        if self.across.is_empty() && first != Some(0) {
            // It begins with the end of a message whose start is not here.
            if !after_whole {
                fed.lost.push(id.to_owned());
            }
            at = first.unwrap_or(data.len());
        }
        self.across.push(id.to_owned());
        while at < self.open.len() {
            match frame_length(&self.open[at..]) {
                Ok(Some(length)) if at + length <= self.open.len() => {
                    let mut here = vec![id.to_owned()];
                    std::mem::swap(&mut here, &mut self.across);
                    fed.closed.extend(here.iter().filter(|tranche| *tranche != id).cloned());
                    fed.mails.push(read_frame(&self.open[at..at + length], here));
                    at += length;
                }
                Ok(_) => {
                    self.open.drain(..at);
                    return fed;
                }
                Err(()) => {
                    fed.lost.append(&mut self.across.clone());
                    break;
                }
            }
        }
        self.open.clear();
        fed.closed.append(&mut self.across);
        fed
    }

    /// No more tranches: a message still open will never be whole.
    pub fn finish(&mut self) -> Fed {
        let mut fed = Fed::default();
        self.give_up(&mut fed);
        fed
    }

    fn give_up(&mut self, fed: &mut Fed) {
        self.open.clear();
        fed.lost.extend(self.across.iter().cloned());
        fed.closed.append(&mut self.across);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::crypto::random_bytes;

    /// What a tranche carries: a 64 KiB bucket less what the envelope takes of it, the length and the header.
    pub(crate) const DATA_LENGTH: usize = crate::envelope::MAX_PLAINTEXT_LENGTH - (33_554_432 - 65_536) - HEADER_LENGTH;

    pub(crate) fn frame(listed: &ListedMessage, envelope: &[u8]) -> Vec<u8> {
        let mut out = hex::decode(&listed.id).unwrap();
        out.extend(u64::try_from(listed.received_at).unwrap().to_be_bytes());
        let read = match listed.read {
            None => 0,
            Some(read) => READ_SAID | if read { READ } else { 0 },
        };
        out.push(read | if listed.via_smtp() { SMTP } else { 0 });
        out.extend(u32::try_from(envelope.len()).unwrap().to_be_bytes());
        out.extend(envelope);
        out
    }

    /// As `packTranches` on the server.
    pub(crate) fn pack(frames: &[Vec<u8>]) -> Vec<Vec<u8>> {
        let mut starts = vec![0];
        starts.extend(frames.iter().scan(0, |at, frame| {
            *at += frame.len();
            Some(*at)
        }));
        starts.pop();
        let piece = |(n, data): (usize, &[u8])| {
            let from = n * DATA_LENGTH;
            let first = starts.iter().find(|s| (from..from + data.len()).contains(s)).map_or(NO_FIRST, |s| (s - from) as u32);
            let mut out = vec![VERSION];
            out.extend(first.to_be_bytes());
            out.extend((data.len() as u32).to_be_bytes());
            out.extend(data);
            out.resize(HEADER_LENGTH + DATA_LENGTH, 0);
            out
        };
        frames.concat().chunks(DATA_LENGTH).enumerate().map(piece).collect()
    }

    fn mail(bucket: usize) -> (ListedMessage, Vec<u8>) {
        let id = hex::encode(random_bytes::<16>());
        let listed = ListedMessage { id, size: bucket as u32, received_at: 7, read: Some(true), origin: Some("smtp".into()) };
        (listed, vec![random_bytes::<1>()[0]; bucket + 62])
    }

    /// Feeds tranches named by their number, `damaged` ones as if they did not open, leaving out `missing`.
    fn unpack(tranches: &[Vec<u8>], damaged: &[usize], missing: &[usize]) -> Fed {
        let mut unpacker = Unpacker::default();
        let mut all = Fed::default();
        let mut take = |fed: Fed| {
            all.mails.extend(fed.mails);
            all.lost.extend(fed.lost);
            all.closed.extend(fed.closed);
        };
        for (n, plain) in tranches.iter().enumerate().filter(|(n, _)| !missing.contains(n)) {
            take(unpacker.feed(&n.to_string(), false, (!damaged.contains(&n)).then_some(plain)));
        }
        take(unpacker.finish());
        all.lost.sort();
        all.lost.dedup();
        all
    }

    fn ids(fed: &Fed) -> Vec<&str> {
        fed.mails.iter().map(|mail| mail.listed.id.as_str()).collect()
    }

    #[test]
    fn messages_come_out_as_they_went_in_however_they_fall_across_the_tranches() {
        let mails = [mail(4096), mail(262_144), mail(4096), mail(65_536), mail(8192)];
        let frames: Vec<_> = mails.iter().map(|(listed, envelope)| frame(listed, envelope)).collect();
        let tranches = pack(&frames);
        assert_eq!(tranches.len(), 6);
        let fed = unpack(&tranches, &[], &[]);
        let got: Vec<_> = fed.mails.iter().map(|m| (m.listed.clone(), m.envelope.clone())).collect();
        assert_eq!(got, mails);
        assert_eq!((fed.closed, fed.lost), ((0..6).map(|n| n.to_string()).collect(), vec![]));
        assert_eq!(fed.mails[1].tranches, ["0", "1", "2", "3", "4"]);
        // A header split between two tranches, and a message that ends exactly with one.
        for shift in 0..40 {
            let mut padded = mail(4096);
            padded.0.received_at = shift;
            let mut head = frame(&padded.0, &padded.1);
            let filler = pack(&[frame(&mails[3].0, &mails[3].1), std::mem::take(&mut head), frame(&mails[0].0, &mails[0].1)]);
            assert_eq!(unpack(&filler, &[], &[]).mails.len(), 3);
        }
    }

    #[test]
    fn a_header_split_at_any_byte_is_put_together() {
        let (first, second) = (mail(4096), mail(4096));
        let whole = [frame(&first.0, &first.1), frame(&second.0, &second.1)].concat();
        for cut in first.1.len() + 25..first.1.len() + 70 {
            let tranche = |from: u32, data: &[u8]| {
                let mut out = vec![VERSION];
                out.extend(from.to_be_bytes());
                out.extend((data.len() as u32).to_be_bytes());
                out.extend(data);
                out
            };
            let start = first.1.len() + FRAME_HEADER_LENGTH;
            let rest = if cut <= start { (start - cut) as u32 } else { NO_FIRST };
            let fed = unpack(&[tranche(0, &whole[..cut]), tranche(rest, &whole[cut..])], &[], &[]);
            assert_eq!((fed.mails.len(), fed.lost.len()), (2, 0), "cut at {cut}");
        }
    }

    #[test]
    fn taken_up_again_after_a_whole_tranche_the_end_of_its_last_message_is_not_lost() {
        let mails = [mail(65_536), mail(4096)];
        let tranches = pack(&mails.iter().map(|(listed, envelope)| frame(listed, envelope)).collect::<Vec<_>>());
        for after_whole in [true, false] {
            let fed = Unpacker::default().feed("1", after_whole, Some(&tranches[1]));
            assert_eq!((fed.mails.len(), fed.closed.len(), fed.lost.is_empty()), (1, 1, after_whole));
        }
    }

    #[test]
    fn a_damaged_or_missing_tranche_only_costs_the_messages_it_had_a_piece_of() {
        let mails = [mail(4096), mail(131_072), mail(4096), mail(4096), mail(131_072), mail(4096)];
        let tranches = pack(&mails.iter().map(|(listed, envelope)| frame(listed, envelope)).collect::<Vec<_>>());
        assert_eq!(tranches.len(), 5);
        let id = |n: usize| mails[n].0.id.as_str();
        let fed = unpack(&tranches, &[1], &[]);
        assert_eq!(ids(&fed), [id(0), id(2), id(3), id(4), id(5)]);
        assert_eq!(fed.lost, ["0", "1", "2"]);
        assert_eq!(fed.closed, ["0", "1", "2", "3", "4"]);
        let fed = unpack(&tranches, &[], &[1]);
        assert_eq!(ids(&fed), [id(0), id(2), id(3), id(4), id(5)]);
        assert_eq!(fed.lost, ["0", "2"]);
        let fed = unpack(&tranches, &[], &[4]);
        assert_eq!(ids(&fed), [id(0), id(1), id(2), id(3)]);
        assert_eq!(fed.lost, ["2", "3"]);
        assert_eq!(fed.closed.len(), 4);
        // Not a tranche, however it opened.
        for broken in [vec![], vec![0; 9], vec![2; 100], [&[1][..], &[0; 4], &[0xff; 4]].concat()] {
            let mut some = tranches.clone();
            some[0] = broken;
            let fed = unpack(&some, &[], &[]);
            assert_eq!(ids(&fed), [id(2), id(3), id(4), id(5)]);
        }
    }
}
