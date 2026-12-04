//! Wire format for messages the bot sends up (`CustomMessageOutbound`),
//! shared by the bot and the browser module (`web/`).
//!
//! Each message is a single `KeyValuePair` body, the same layout
//! catscope-rust-bot's `message::KeyValuePair` reads and writes:
//!
//! ```text
//! [key_len: u8 = 1][key: u8][value_len: u16 LE][value]
//! ```
//!
//! On stdout the bot encrypts this body inside a COMMAND_CUSTOM frame.
//! `decode` expects the *decrypted plaintext body*: what the Go brain has
//! after `instance.StdoutCustom` strips the frame and decrypts it.
//!
//! The variants below are placeholders. Replace them with your own and
//! keep the key flags unique. 3 is the inbound wallet key, and 200/201 are
//! the common account-usage/bundler-tip keys.
use serde::{Deserialize, Serialize};
use std::fmt;

mod slot_time;
pub use slot_time::{LatencyStats, SLOT_WINDOW, SlotTimeReport};

/// Largest value the Go side accepts (`catmsg.MaxValueSize` = 4096 - 64 - 128).
/// A bigger value makes the Go brain's stdout decode fail, so `encode`
/// rejects it here first.
pub const MAX_VALUE_SIZE: usize = 3904;

pub const KEY_FLAG_ITEMS: u8 = 10;
pub const KEY_FLAG_TABLE: u8 = 11;
pub const KEY_FLAG_SLOT_TIME: u8 = 12;

/// Placeholder table payload. Sent as JSON and handed to the browser's
/// `RenderTable` as a plain JS object.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MyCustomJSONStruct {
    pub title: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum CustomMessageOutbound {
    #[default]
    Blank,
    /// Placeholder: opaque byte blobs, handed to the browser's `Render`.
    /// Value layout: `[count: u16 LE]` then `count` x `[len: u16 LE][bytes]`.
    Items(Vec<Vec<u8>>),
    /// Placeholder: value is `MyCustomJSONStruct` as JSON.
    Table(MyCustomJSONStruct),
    /// Slot-time and transaction response-time stats for one window of
    /// `SLOT_WINDOW` slots. Layout in `slot_time.rs`.
    SlotTime(SlotTimeReport),
}

#[derive(Debug)]
pub enum WireError {
    /// Input ended before a length prefix said it would.
    Truncated,
    /// Key length byte wasn't 1.
    BadKeyLength(usize),
    /// A value is over `MAX_VALUE_SIZE`, or a count/item is over a u16 length prefix.
    TooLarge(usize),
    Json(serde_json::Error),
    /// A `SlotTime` value is NaN or infinite.
    NotFinite,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WireError::Truncated => write!(f, "message truncated"),
            WireError::BadKeyLength(n) => write!(f, "expected 1-byte key, got {n}"),
            WireError::TooLarge(n) => write!(f, "{n} exceeds the size limit"),
            WireError::Json(e) => write!(f, "json: {e}"),
            WireError::NotFinite => write!(f, "slot time: number is NaN or infinite"),
        }
    }
}

impl std::error::Error for WireError {}

impl From<serde_json::Error> for WireError {
    fn from(e: serde_json::Error) -> Self {
        WireError::Json(e)
    }
}

fn u16_len(n: usize) -> Result<[u8; 2], WireError> {
    u16::try_from(n)
        .map(u16::to_le_bytes)
        .map_err(|_| WireError::TooLarge(n))
}

/// Splits `n` bytes off the front of `buf`.
fn take<'a>(buf: &mut &'a [u8], n: usize) -> Result<&'a [u8], WireError> {
    if buf.len() < n {
        return Err(WireError::Truncated);
    }
    let (head, tail) = buf.split_at(n);
    *buf = tail;
    Ok(head)
}

fn take_u16(buf: &mut &[u8]) -> Result<usize, WireError> {
    let b = take(buf, 2)?;
    Ok(u16::from_le_bytes([b[0], b[1]]) as usize)
}

impl CustomMessageOutbound {
    /// Encodes to a `KeyValuePair` body. `Blank` encodes to an empty vec.
    pub fn encode(&self) -> Result<Vec<u8>, WireError> {
        let (key, value) = match self {
            CustomMessageOutbound::Blank => return Ok(Vec::new()),
            CustomMessageOutbound::Items(items) => {
                let mut v = Vec::new();
                v.extend_from_slice(&u16_len(items.len())?);
                for item in items {
                    v.extend_from_slice(&u16_len(item.len())?);
                    v.extend_from_slice(item);
                }
                (KEY_FLAG_ITEMS, v)
            }
            CustomMessageOutbound::Table(t) => (KEY_FLAG_TABLE, serde_json::to_vec(t)?),
            CustomMessageOutbound::SlotTime(r) => (KEY_FLAG_SLOT_TIME, r.encode()?),
        };
        if value.len() > MAX_VALUE_SIZE {
            return Err(WireError::TooLarge(value.len()));
        }
        let mut out = Vec::with_capacity(4 + value.len());
        out.push(1);
        out.push(key);
        out.extend_from_slice(&u16_len(value.len())?);
        out.extend_from_slice(&value);
        Ok(out)
    }

    /// Decodes a `KeyValuePair` body. Unknown keys decode to `Blank`, the
    /// same way the bot treats unknown inbound keys.
    pub fn decode(mut buf: &[u8]) -> Result<Self, WireError> {
        let key_len = take(&mut buf, 1)?[0] as usize;
        if key_len != 1 {
            return Err(WireError::BadKeyLength(key_len));
        }
        let key = take(&mut buf, 1)?[0];
        let value_len = take_u16(&mut buf)?;
        let mut value = take(&mut buf, value_len)?;
        match key {
            KEY_FLAG_ITEMS => {
                let count = take_u16(&mut value)?;
                let mut items = Vec::with_capacity(count);
                for _ in 0..count {
                    let n = take_u16(&mut value)?;
                    items.push(take(&mut value, n)?.to_vec());
                }
                Ok(CustomMessageOutbound::Items(items))
            }
            KEY_FLAG_TABLE => Ok(CustomMessageOutbound::Table(serde_json::from_slice(value)?)),
            KEY_FLAG_SLOT_TIME => Ok(CustomMessageOutbound::SlotTime(SlotTimeReport::decode(
                value,
            )?)),
            _ => Ok(CustomMessageOutbound::Blank),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(m: CustomMessageOutbound) {
        let bytes = m.encode().unwrap();
        assert_eq!(CustomMessageOutbound::decode(&bytes).unwrap(), m);
    }

    #[test]
    fn items_roundtrip() {
        roundtrip(CustomMessageOutbound::Items(vec![
            b"hello".to_vec(),
            vec![],
            vec![0xff; 300],
        ]));
    }

    #[test]
    fn table_roundtrip() {
        roundtrip(CustomMessageOutbound::Table(MyCustomJSONStruct {
            title: "pools".into(),
            columns: vec!["mint".into(), "price".into()],
            rows: vec![vec!["So11...".into(), "142.1".into()]],
        }));
    }

    // Pinned golden bodies: a format change must update these on purpose.
    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn items_golden() {
        let b = CustomMessageOutbound::Items(vec![b"alpha".to_vec(), vec![]])
            .encode()
            .unwrap();
        assert_eq!(hex(&b), "010a0b0002000500616c7068610000");
    }

    #[test]
    fn table_golden() {
        let json = r#"{"title":"t","columns":["a"],"rows":[["1"]]}"#;
        let b = CustomMessageOutbound::Table(MyCustomJSONStruct {
            title: "t".into(),
            columns: vec!["a".into()],
            rows: vec![vec!["1".into()]],
        })
        .encode()
        .unwrap();
        assert_eq!(hex(&b), format!("010b2c00{}", hex(json.as_bytes())));
    }

    #[test]
    fn oversize_rejected() {
        let r = CustomMessageOutbound::Items(vec![vec![0; MAX_VALUE_SIZE]]).encode();
        assert!(matches!(r, Err(WireError::TooLarge(_))));
    }

    fn sample_report() -> SlotTimeReport {
        SlotTimeReport {
            start_slot: 312_000,
            end_slot: 313_000,
            slot_ms: LatencyStats {
                count: 998,
                mean_ms: 401.5,
                median_ms: 398.0,
                stddev_ms: 22.25,
            },
            tx_ms: LatencyStats {
                count: 3,
                mean_ms: 812.0,
                median_ms: 790.0,
                stddev_ms: 40.5,
            },
            tx_unseen: 1,
        }
    }

    #[test]
    fn slot_time_roundtrip() {
        roundtrip(CustomMessageOutbound::SlotTime(sample_report()));
        roundtrip(CustomMessageOutbound::SlotTime(SlotTimeReport::default()));
    }

    #[test]
    fn slot_time_rejects_non_finite() {
        let mut r = sample_report();
        r.tx_ms.mean_ms = f64::NAN;
        assert!(matches!(
            CustomMessageOutbound::SlotTime(r).encode(),
            Err(WireError::NotFinite)
        ));

        // Hand-patch a valid body so slot mean is +inf: header 4 + slots 16 + count 4.
        let mut b = CustomMessageOutbound::SlotTime(sample_report())
            .encode()
            .unwrap();
        b[24..32].copy_from_slice(&f64::INFINITY.to_le_bytes());
        assert!(matches!(
            CustomMessageOutbound::decode(&b),
            Err(WireError::NotFinite)
        ));
    }

    #[test]
    fn slot_time_golden() {
        let r = SlotTimeReport {
            start_slot: 1000,
            end_slot: 2000,
            slot_ms: LatencyStats {
                count: 2,
                mean_ms: 1.0,
                median_ms: 0.5,
                stddev_ms: 2.0,
            },
            tx_ms: LatencyStats::default(),
            tx_unseen: 7,
        };
        let b = CustomMessageOutbound::SlotTime(r).encode().unwrap();
        assert_eq!(
            hex(&b),
            concat!(
                "010c4c00",         // key 12, value_len 76
                "e803000000000000", // start_slot 1000
                "d007000000000000", // end_slot 2000
                "02000000",         // slot count 2
                "000000000000f03f", // mean 1.0
                "000000000000e03f", // median 0.5
                "0000000000000040", // stddev 2.0
                "00000000",         // tx count 0
                "0000000000000000",
                "0000000000000000",
                "0000000000000000",
                "07000000", // tx_unseen 7
            )
        );
    }

    #[test]
    fn blank_is_empty() {
        assert!(CustomMessageOutbound::Blank.encode().unwrap().is_empty());
    }

    #[test]
    fn unknown_key_is_blank() {
        assert_eq!(
            CustomMessageOutbound::decode(&[1, 0xEE, 0, 0]).unwrap(),
            CustomMessageOutbound::Blank
        );
    }

    #[test]
    fn truncated_errors() {
        let bytes = CustomMessageOutbound::Items(vec![b"abc".to_vec()])
            .encode()
            .unwrap();
        assert!(matches!(
            CustomMessageOutbound::decode(&bytes[..bytes.len() - 1]),
            Err(WireError::Truncated)
        ));
    }
}
