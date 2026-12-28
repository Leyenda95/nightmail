//! The little CBOR the phone's messages need, in the canonical form CTAP2 requires.
//!
//! Reading copies nothing: every [`Value`] points into the decrypted message, so a secret in it goes away with that
//! buffer. What arrives is hostile input: lengths are checked against what is left before using them, nesting is
//! limited, and anything that is not canonical is refused (repeated or unordered keys, longer lengths than needed,
//! bytes left over), so a message has only one reading.

use super::cable::Broken;

/// Deepest nesting accepted.
const MAX_DEPTH: u8 = 16;

/// Without `Debug`: it may hold a secret.
#[derive(PartialEq)]
pub enum Value<'a> {
    Number(i64),
    Bytes(&'a [u8]),
    Text(&'a str),
    List(Vec<Value<'a>>),
    Map(Vec<(Value<'a>, Value<'a>)>),
    Bool(bool),
    /// `null`, a float… nothing we ask for.
    Other,
}

impl<'a> Value<'a> {
    /// The only value in `data`.
    pub fn read(mut data: &'a [u8]) -> Result<Self, Broken> {
        let value = read(&mut data, MAX_DEPTH)?;
        if data.is_empty() { Ok(value) } else { Err(Broken("CBOR: bytes left over")) }
    }

    fn get(&self, key: &Value<'_>) -> Option<&Value<'a>> {
        let Value::Map(pairs) = self else { return None };
        pairs.iter().find(|(k, _)| k == key).map(|(_, value)| value)
    }

    /// The value under a number, if this is a map that has it.
    pub fn at(&self, key: i64) -> Option<&Value<'a>> {
        self.get(&Value::Number(key))
    }

    /// The value under a text, if this is a map that has it.
    pub fn field(&self, key: &str) -> Option<&Value<'a>> {
        self.get(&Value::Text(key))
    }

    pub fn bytes(&self) -> Option<&'a [u8]> {
        if let Value::Bytes(bytes) = self { Some(bytes) } else { None }
    }

    pub fn bool(&self) -> Option<bool> {
        if let Value::Bool(value) = self { Some(*value) } else { None }
    }

    /// Whether this is a list with that text in it.
    pub fn lists(&self, text: &str) -> bool {
        matches!(self, Value::List(items) if items.contains(&Value::Text(text)))
    }

    /// The texts of this list for the log: whoever wrote them, only short names of plain letters get there.
    pub fn names(&self) -> String {
        let Value::List(items) = self else { return String::new() };
        let plain =
            |name: &&str| name.len() <= 32 && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c));
        let names = items.iter().filter_map(|item| if let Value::Text(name) = item { Some(*name) } else { None });
        names.filter(plain).take(20).collect::<Vec<_>>().join(", ")
    }
}

fn take<'a>(data: &mut &'a [u8], length: u64) -> Result<&'a [u8], Broken> {
    let split = usize::try_from(length).ok().and_then(|length| data.split_at_checked(length));
    let (taken, rest) = split.ok_or(Broken("CBOR: cut short"))?;
    *data = rest;
    Ok(taken)
}

/// The type and the number of an item's head.
fn head(data: &mut &[u8]) -> Result<(u8, u8, u64), Broken> {
    let first = take(data, 1)?[0];
    let (kind, short) = (first >> 5, first & 31);
    let number = match short {
        0..=23 => return Ok((kind, short, u64::from(short))),
        24..=27 => take(data, 1 << (short - 24))?.iter().fold(0, |n, byte| n << 8 | u64::from(*byte)),
        _ => return Err(Broken("CBOR: no length")),
    };
    // A float keeps its bits whatever they are; any other number uses the shortest form.
    let least = [24, 0x100, 0x1_0000, 0x1_0000_0000][usize::from(short - 24)];
    if kind != 7 && number < least { Err(Broken("CBOR: not the shortest form")) } else { Ok((kind, short, number)) }
}

fn read<'a>(data: &mut &'a [u8], depth: u8) -> Result<Value<'a>, Broken> {
    let deeper = || depth.checked_sub(1).ok_or(Broken("CBOR: too deep"));
    let (kind, short, number) = head(data)?;
    let signed = || i64::try_from(number).map_err(|_| Broken("CBOR: number too large"));
    Ok(match kind {
        0 => Value::Number(signed()?),
        1 => Value::Number(-1 - signed()?),
        2 => Value::Bytes(take(data, number)?),
        3 => Value::Text(std::str::from_utf8(take(data, number)?).map_err(|_| Broken("CBOR: text"))?),
        // No room is reserved for the length announced: each item takes at least one byte that has to be there.
        4 => {
            let depth = deeper()?;
            Value::List((0..number).map(|_| read(data, depth)).collect::<Result<_, _>>()?)
        }
        5 => {
            let depth = deeper()?;
            let mut pairs = Vec::new();
            let mut last: &[u8] = &[];
            for _ in 0..number {
                let start = *data;
                let key = read(data, depth)?;
                let encoded = &start[..start.len() - data.len()];
                if !last.is_empty() && order(last) >= order(encoded) {
                    return Err(Broken("CBOR: keys out of order"));
                }
                last = encoded;
                pairs.push((key, read(data, depth)?));
            }
            Value::Map(pairs)
        }
        7 => match short {
            20 | 21 => Value::Bool(short == 21),
            22 | 23 | 25..=27 => Value::Other,
            _ => return Err(Broken("CBOR: simple value")),
        },
        _ => return Err(Broken("CBOR: tag")),
    })
}

/// How CTAP2 sorts the keys of a map: by type, then the shortest, then byte by byte.
fn order(key: &[u8]) -> (u8, usize, &[u8]) {
    (key.first().map_or(0, |first| first >> 5), key.len(), key)
}

// ---------- Writing ----------

fn write_head(kind: u8, number: u64) -> Vec<u8> {
    let kind = kind << 5;
    let bytes = number.to_be_bytes();
    match number {
        0..=23 => vec![kind | bytes[7]],
        24..=0xff => vec![kind | 24, bytes[7]],
        0x100..=0xffff => [&[kind | 25], &bytes[6..]].concat(),
        0x1_0000..=0xffff_ffff => [&[kind | 26], &bytes[4..]].concat(),
        _ => [&[kind | 27], &bytes[..]].concat(),
    }
}

pub fn number(value: i64) -> Vec<u8> {
    if value < 0 { write_head(1, value.unsigned_abs() - 1) } else { write_head(0, value.unsigned_abs()) }
}

pub fn bytes(value: &[u8]) -> Vec<u8> {
    [write_head(2, value.len() as u64), value.to_vec()].concat()
}

pub fn text(value: &str) -> Vec<u8> {
    [write_head(3, value.len() as u64), value.as_bytes().to_vec()].concat()
}

pub fn bool(value: bool) -> Vec<u8> {
    vec![if value { 0xf5 } else { 0xf4 }]
}

pub fn list(items: &[Vec<u8>]) -> Vec<u8> {
    [write_head(4, items.len() as u64), items.concat()].concat()
}

/// A map of values already written, sorted as CTAP2 requires.
pub fn map<const N: usize>(mut pairs: [(Vec<u8>, Vec<u8>); N]) -> Vec<u8> {
    pairs.sort_by(|(a, _), (b, _)| order(a).cmp(&order(b)));
    let body = pairs.into_iter().flat_map(|(key, value)| [key, value]).collect::<Vec<_>>().concat();
    [write_head(5, N as u64), body].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(data: &[u8]) -> &'static str {
        Value::read(data).err().expect("refused").0
    }

    fn sample() -> Vec<u8> {
        map([
            (text("displayName"), text("ñ")),
            (text("id"), bytes(&[7; 300])),
            (text("alg"), number(-257)),
            (number(3), list(&[bool(true), bool(false), number(1_700_000_000), number(i64::MAX), number(i64::MIN)])),
        ])
    }

    #[test]
    fn what_is_written_is_read_back_in_order() {
        let data = sample();
        assert_eq!(data[..2], [0xa4, 0x03]);
        assert_eq!(data[data.len() - 15..][..12], *b"\x6bdisplayName");
        let value = Value::read(&data).unwrap();
        assert_eq!(value.field("id").unwrap().bytes().unwrap(), [7; 300]);
        assert!(value.field("alg") == Some(&Value::Number(-257)));
        assert!(value.field("displayName") == Some(&Value::Text("ñ")));
        let items = [
            Value::Bool(true),
            Value::Bool(false),
            Value::Number(1_700_000_000),
            Value::Number(i64::MAX),
            Value::Number(i64::MIN),
        ];
        assert!(value.at(3) == Some(&Value::List(items.into())));
        assert!(value.at(4).is_none() && value.field("none").is_none());
        // Asking a value for what it is not gives nothing.
        assert!(value.bytes().is_none() && value.bool().is_none() && !value.lists("id"));
    }

    #[test]
    fn a_message_cut_anywhere_is_an_error() {
        let data = sample();
        for cut in 0..data.len() {
            assert!(Value::read(&data[..cut]).is_err(), "{cut}");
        }
    }

    #[test]
    fn impossible_lengths_and_endless_nesting_are_errors() {
        for kind in [2u8, 3, 4, 5] {
            assert_eq!(refused(&[kind << 5 | 27, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]), "CBOR: cut short");
        }
        assert_eq!(refused(&[0x81; 100_000]), "CBOR: too deep");
        assert_eq!(refused(&[0xa1; 100_000]), "CBOR: too deep");
        assert_eq!(refused(&[0x1b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]), "CBOR: number too large");
    }

    #[test]
    fn only_the_canonical_form_is_read() {
        assert_eq!(refused(&[0xa2, 1, 0, 1, 0]), "CBOR: keys out of order");
        assert_eq!(refused(&[0xa2, 2, 0, 1, 0]), "CBOR: keys out of order");
        assert_eq!(refused(&[0x18, 23]), "CBOR: not the shortest form");
        assert_eq!(refused(&[0x59, 0, 1, 7]), "CBOR: not the shortest form");
        assert_eq!(refused(&[0xa0, 0]), "CBOR: bytes left over");
        assert_eq!(refused(&[0x5f, 0xff]), "CBOR: no length");
        assert_eq!(refused(&[0xc0, 0]), "CBOR: tag");
        assert_eq!(refused(&[0xf8, 0xff]), "CBOR: simple value");
        assert_eq!(refused(&[0x61, 0xff]), "CBOR: text");
        assert_eq!(refused(&[]), "CBOR: cut short");
        assert!(Value::read(&[0xf6]).unwrap() == Value::Other);
        assert!(Value::read(&[0xf9, 0, 0]).unwrap() == Value::Other);
    }
}
