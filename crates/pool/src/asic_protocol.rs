//! Stratum v1 in Bitcoin's form, for the ASIC lanes (docs/plans/
//! asic-lanes.md, part 2): what SHA-256d and Scrypt mining machines speak,
//! unchanged, so they connect as they would to a Bitcoin or Litecoin pool.
//!
//! ```text
//! → {"id":1,"method":"mining.configure","params":[["version-rolling"],{"version-rolling.mask":"ffffffff"}]}
//! ← {"id":1,"result":{"version-rolling":true,"version-rolling.mask":"1fffe000"},"error":null}
//! → {"id":2,"method":"mining.subscribe","params":["bmminer/2.0"]}
//! ← {"id":2,"result":[[["mining.set_difficulty","…"],["mining.notify","…"]],"<extranonce1>",4],"error":null}
//! → {"id":3,"method":"mining.authorize","params":["kstd1….rig1","x"]}
//! ← {"id":3,"result":true,"error":null}
//! ← {"id":null,"method":"mining.set_difficulty","params":[8192]}
//! ← {"id":null,"method":"mining.notify","params":["<job>","<prevhash>","<coinb1>","<coinb2>",[<branch>],"<version>","<nbits>","<ntime>",true]}
//! → {"id":4,"method":"mining.submit","params":["kstd1….rig1","<job>","<extranonce2>","<ntime>","<nonce>","<version bits>"]}
//! ← {"id":4,"result":true,"error":null}
//! ```
//!
//! Difficulty is Bitcoin's: a share at difficulty `d` meets `DIFF1 / d`.
//! Scrypt pools count it 65,536 times larger (Litecoin's convention, which
//! Scrypt mining machines follow): `DIFF1 × 65,536 / d`. Inside the pool a
//! difficulty is kept in 1/65,536ths ([`Difficulty`]), so a small miner can
//! be given less than 1 without floating point in any check.
//!
//! Every line is hostile input (engineering-rules.md): bounded before it is read, each
//! field checked for type and size, anything else refused with an error,
//! never a panic. Fuzzed: `fuzz/fuzz_targets/pool_asic_stratum.rs`.

use primitive_types::U256;
use serde_json::{json, Value};

use crate::parent::{ParentWork, EXTRANONCE1_LEN, EXTRANONCE2_LEN, SEND_TAG_LEN};
use crate::protocol::{clean_text, hex_fixed, id_of, str_at, Id, ProtocolError, MAX_LINE};

/// The longest user name read (`<address>.<worker>`).
pub const MAX_USER: usize = 160;
/// The longest password read (machines send all sorts; it is not used).
pub const MAX_PASSWORD: usize = 256;

/// Job ids are 8 hex characters, as on the KSTD lanes.
pub const JOB_ID_LEN: usize = 8;
/// Bitcoin's difficulty-1 target.
pub fn diff1() -> U256 {
    U256::from(0xffffu64) << 208
}

/// A share difficulty in 1/65,536ths of Bitcoin's difficulty 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Difficulty(pub u64);

impl Difficulty {
    pub const ONE: Difficulty = Difficulty(1 << 16);

    /// From a whole stratum difficulty.
    pub fn whole(d: u64) -> Difficulty {
        Difficulty(d.saturating_mul(1 << 16))
    }

    /// From a number a miner sent in its lane's units (Litecoin's for
    /// Scrypt, which are exactly this fixed-point value), if it is a
    /// positive finite one. The float is only read here, never used in a
    /// check.
    pub fn from_json(v: &Value, scrypt: bool) -> Option<Difficulty> {
        let d = v.as_f64()?;
        if !d.is_finite() || d <= 0.0 {
            return None;
        }
        let q = if scrypt { d } else { d * 65_536.0 };
        // Far past any machine; saturate there.
        let q = q.min((1u64 << 62) as f64);
        Some(Difficulty((q as u64).max(1)))
    }

    /// As sent in `mining.set_difficulty`, in this lane's units.
    pub fn to_json(self, scrypt: bool) -> Value {
        if scrypt {
            // Litecoin's units are 65,536 times Bitcoin's: exactly the
            // fixed-point value.
            json!(self.0)
        } else if self.0.is_multiple_of(1 << 16) {
            json!(self.0 >> 16)
        } else {
            json!(self.0 as f64 / 65_536.0)
        }
    }

    /// The share target, `DIFF1 / d` in Bitcoin's units, the same on both
    /// lanes (Scrypt's stratum difficulty `d` means `DIFF1 × 65,536 / d`,
    /// and its fixed-point value is `d`).
    pub fn target(self) -> U256 {
        diff1() * U256::from(1u64 << 16) / U256::from(self.0.max(1))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum AsicRequest {
    Subscribe {
        id: Id,
        agent: String,
    },
    /// `<KSTD address>.<worker>`, and the password, which the pool reads
    /// but doesn't use: parent payout addresses come only in a message
    /// signed by the KSTD key (`POST /miner/<address>/addresses`).
    Authorize {
        id: Id,
        user: String,
        password: String,
    },
    /// BIP310: the extensions asked for, and for version rolling the mask
    /// the miner offers.
    Configure {
        id: Id,
        extensions: Vec<String>,
        version_mask: Option<u32>,
    },
    /// The miner's wish, as sent: a positive number in the lane's units.
    SuggestDifficulty {
        id: Id,
        difficulty: Value,
    },
    ExtranonceSubscribe {
        id: Id,
    },
    Submit {
        id: Id,
        job: String,
        extranonce2: [u8; EXTRANONCE2_LEN],
        ntime: u32,
        nonce: u32,
        version_bits: Option<u32>,
    },
}

fn u32_hex(text: &str, what: &'static str) -> Result<u32, ProtocolError> {
    Ok(u32::from_be_bytes(hex_fixed::<4>(text, what)?))
}

/// Reads one line from a mining machine (without its newline).
pub fn parse_request(line: &[u8]) -> Result<AsicRequest, ProtocolError> {
    if line.len() > MAX_LINE {
        return Err(ProtocolError::TooLong);
    }
    let v: Value = serde_json::from_slice(line).map_err(|_| ProtocolError::NotRequest)?;
    let obj = v.as_object().ok_or(ProtocolError::NotRequest)?;
    let id = id_of(obj.get("id").unwrap_or(&Value::Null))?;
    let method = obj
        .get("method")
        .and_then(Value::as_str)
        .ok_or(ProtocolError::NotRequest)?;
    let empty = Vec::new();
    let params = match obj.get("params") {
        None | Some(Value::Null) => &empty,
        Some(Value::Array(a)) if a.len() <= 8 => a,
        Some(_) => return Err(ProtocolError::BadParams("params")),
    };
    match method {
        "mining.subscribe" => {
            let agent = params.first().and_then(Value::as_str).unwrap_or("");
            if agent.len() > 256 {
                return Err(ProtocolError::BadParams("agent"));
            }
            Ok(AsicRequest::Subscribe {
                id,
                agent: clean_text(agent, crate::protocol::MAX_AGENT),
            })
        }
        "mining.authorize" => Ok(AsicRequest::Authorize {
            id,
            user: str_at(params, 0, "user", MAX_USER)?.to_string(),
            password: match params.get(1) {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) if s.len() <= MAX_PASSWORD => s.clone(),
                Some(_) => return Err(ProtocolError::BadParams("password")),
            },
        }),
        "mining.configure" => {
            let names = params
                .first()
                .and_then(Value::as_array)
                .ok_or(ProtocolError::BadParams("extensions"))?;
            if names.len() > 8 {
                return Err(ProtocolError::BadParams("extensions"));
            }
            let mut extensions = Vec::new();
            for n in names {
                let n = n.as_str().ok_or(ProtocolError::BadParams("extensions"))?;
                if n.len() > 32 {
                    return Err(ProtocolError::BadParams("extensions"));
                }
                extensions.push(clean_text(n, 32));
            }
            let version_mask = match params
                .get(1)
                .and_then(Value::as_object)
                .and_then(|o| o.get("version-rolling.mask"))
            {
                None => None,
                Some(Value::String(s)) => Some(u32_hex(s, "version-rolling.mask")?),
                Some(_) => return Err(ProtocolError::BadParams("version-rolling.mask")),
            };
            Ok(AsicRequest::Configure {
                id,
                extensions,
                version_mask,
            })
        }
        // Read in the lane's units by the server, which knows the lane.
        "mining.suggest_difficulty" => {
            let raw = params
                .first()
                .filter(|v| Difficulty::from_json(v, false).is_some())
                .ok_or(ProtocolError::BadParams("difficulty"))?;
            Ok(AsicRequest::SuggestDifficulty {
                id,
                difficulty: raw.clone(),
            })
        }
        "mining.extranonce.subscribe" => Ok(AsicRequest::ExtranonceSubscribe { id }),
        "mining.submit" => {
            // The user is sent again; the session's authorized one counts.
            str_at(params, 0, "user", MAX_USER)?;
            let job = str_at(params, 1, "job", JOB_ID_LEN)?;
            if job.len() != JOB_ID_LEN || !job.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ProtocolError::BadParams("job"));
            }
            let extranonce2 = hex_fixed::<EXTRANONCE2_LEN>(
                str_at(params, 2, "extranonce2", EXTRANONCE2_LEN * 2)?,
                "extranonce2",
            )?;
            let ntime = u32_hex(str_at(params, 3, "ntime", 8)?, "ntime")?;
            let nonce = u32_hex(str_at(params, 4, "nonce", 8)?, "nonce")?;
            let version_bits = match params.get(5) {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(u32_hex(s, "version bits")?),
                Some(_) => return Err(ProtocolError::BadParams("version bits")),
            };
            Ok(AsicRequest::Submit {
                id,
                job: job.to_ascii_lowercase(),
                extranonce2,
                ntime,
                nonce,
                version_bits,
            })
        }
        _ => Err(ProtocolError::UnknownMethod),
    }
}

/// The answer to `mining.subscribe`: the two subscriptions, the session's
/// extranonce1 and the size of the miner's extranonce2.
pub fn subscribed(id: &Id, session: &str, extranonce1: &[u8; EXTRANONCE1_LEN]) -> String {
    crate::protocol::result(
        id,
        json!([
            [
                ["mining.set_difficulty", session],
                ["mining.notify", session]
            ],
            hex::encode(extranonce1),
            EXTRANONCE2_LEN,
        ]),
    )
}

/// The answer to `mining.configure`: version rolling with the agreed mask
/// if it was asked for; every other extension declined.
pub fn configured(id: &Id, extensions: &[String], mask: Option<u32>) -> String {
    let mut result = serde_json::Map::new();
    for e in extensions {
        if e == "version-rolling" {
            if let Some(mask) = mask {
                result.insert("version-rolling".into(), json!(true));
                result.insert("version-rolling.mask".into(), json!(format!("{mask:08x}")));
                continue;
            }
        }
        result.insert(e.clone(), json!(false));
    }
    crate::protocol::result(id, Value::Object(result))
}

pub fn set_difficulty(d: Difficulty, scrypt: bool) -> String {
    json!({"id": null, "method": "mining.set_difficulty", "params": [d.to_json(scrypt)]})
        .to_string()
}

/// A job: everything a mining machine needs to rebuild the header.
/// `mining.notify` for one sending of `work`, its `tag` at the start of
/// `coinb2` ([`crate::parent::SEND_TAG_LEN`]).
pub fn notify(job: &str, work: &ParentWork, tag: &[u8; SEND_TAG_LEN], clean: bool) -> String {
    let branch: Vec<String> = work
        .merkle_branch
        .iter()
        .map(|h| hex::encode(h.0))
        .collect();
    json!({
        "id": null,
        "method": "mining.notify",
        "params": [
            job,
            work.notify_prev_hash(),
            hex::encode(&work.coinb1),
            hex::encode(work.coinb2_for(tag)),
            branch,
            format!("{:08x}", work.version),
            format!("{:08x}", work.bits),
            format!("{:08x}", work.time),
            clean,
        ]
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Result<AsicRequest, ProtocolError> {
        parse_request(s.as_bytes())
    }

    #[test]
    fn what_mining_machines_send_reads_back() {
        assert_eq!(
            parse(r#"{"id":1,"method":"mining.subscribe","params":["bmminer/2.0.0"]}"#).unwrap(),
            AsicRequest::Subscribe {
                id: Id(json!(1)),
                agent: "bmminer/2.0.0".into()
            }
        );
        // No agent at all is fine.
        assert!(parse(r#"{"id":1,"method":"mining.subscribe","params":[]}"#).is_ok());
        assert_eq!(
            parse(r#"{"id":2,"method":"mining.authorize","params":["kstd1abc.rig1","x"]}"#)
                .unwrap(),
            AsicRequest::Authorize {
                id: Id(json!(2)),
                user: "kstd1abc.rig1".into(),
                password: "x".into(),
            }
        );
        assert_eq!(
            parse(r#"{"id":3,"method":"mining.configure","params":[["version-rolling","minimum-difficulty"],{"version-rolling.mask":"ffffffff","version-rolling.min-bit-count":2}]}"#).unwrap(),
            AsicRequest::Configure {
                id: Id(json!(3)),
                extensions: vec!["version-rolling".into(), "minimum-difficulty".into()],
                version_mask: Some(0xffff_ffff),
            }
        );
        assert_eq!(
            parse(r#"{"id":4,"method":"mining.submit","params":["kstd1abc.rig1","0000001a","00000003","6553f100","9a0b1c2d","00004000"]}"#).unwrap(),
            AsicRequest::Submit {
                id: Id(json!(4)),
                job: "0000001a".into(),
                extranonce2: [0, 0, 0, 3],
                ntime: 0x6553_f100,
                nonce: 0x9a0b_1c2d,
                version_bits: Some(0x4000),
            }
        );
        assert!(matches!(
            parse(r#"{"id":5,"method":"mining.submit","params":["u","0000001A","00000003","6553f100","9a0b1c2d"]}"#).unwrap(),
            AsicRequest::Submit { version_bits: None, ref job, .. } if job == "0000001a"
        ));
        assert_eq!(
            parse(r#"{"id":6,"method":"mining.suggest_difficulty","params":[0.5]}"#).unwrap(),
            AsicRequest::SuggestDifficulty {
                id: Id(json!(6)),
                difficulty: json!(0.5)
            }
        );
        assert!(matches!(
            parse(r#"{"id":7,"method":"mining.extranonce.subscribe","params":[]}"#).unwrap(),
            AsicRequest::ExtranonceSubscribe { .. }
        ));
    }

    #[test]
    fn an_over_long_password_is_refused() {
        assert!(parse(&format!(
            r#"{{"id":1,"method":"mining.authorize","params":["u","{}"]}}"#,
            "a".repeat(MAX_PASSWORD + 1)
        ))
        .is_err());
    }

    #[test]
    fn anything_malformed_is_refused() {
        for bad in [
            r#"{"id":1,"method":"mining.submit","params":["u","0000001a","003","6553f100","9a0b1c2d"]}"#,
            r#"{"id":1,"method":"mining.submit","params":["u","0000001a","00000003","6553f1","9a0b1c2d"]}"#,
            r#"{"id":1,"method":"mining.submit","params":["u","0000001a","00000003","6553f100","9a0b1c2dff"]}"#,
            r#"{"id":1,"method":"mining.submit","params":["u","zz00001a","00000003","6553f100","9a0b1c2d"]}"#,
            r#"{"id":1,"method":"mining.submit","params":["u","0000001a","00000003","6553f100","9a0b1c2d",7]}"#,
            r#"{"id":1,"method":"mining.suggest_difficulty","params":[-1]}"#,
            r#"{"id":1,"method":"mining.suggest_difficulty","params":["8"]}"#,
            r#"{"id":1,"method":"mining.configure","params":[{"x":1}]}"#,
            r#"{"id":1,"method":"mining.configure","params":[["version-rolling"],{"version-rolling.mask":7}]}"#,
            r#"{"id":[1],"method":"mining.subscribe","params":[]}"#,
            r#"{"id":1,"method":"mining.authorize","params":[]}"#,
            r#"{"id":1,"method":"mining.get_transactions","params":[]}"#,
            r#"[1,2]"#,
            "",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(
            parse_request(&vec![b' '; MAX_LINE + 1]),
            Err(ProtocolError::TooLong)
        );
    }

    #[test]
    fn difficulty_and_its_targets() {
        // Bitcoin's difficulty 1 is DIFF1; 2 halves it.
        assert_eq!(Difficulty::ONE.target(), diff1());
        assert_eq!(Difficulty::whole(2).target(), diff1() / 2);
        // Half a difficulty doubles it.
        assert_eq!(Difficulty(1 << 15).target(), diff1() * 2);
        // Scrypt: stratum difficulty d means DIFF1 × 65,536 / d, and the
        // fixed-point value is d itself.
        let scrypt = |d: u64| Difficulty::from_json(&json!(d), true).unwrap();
        assert_eq!(scrypt(65_536).target(), diff1());
        assert_eq!(scrypt(1).target(), diff1() * 65_536);
        assert_eq!(scrypt(512).to_json(true), json!(512));
        assert_eq!(Difficulty::whole(1).to_json(false), json!(1));
        assert_eq!(Difficulty(1 << 15).to_json(false), json!(0.5));
        assert_eq!(Difficulty(512).to_json(true), json!(512));
        assert_eq!(
            Difficulty::from_json(&json!(3), false),
            Some(Difficulty::whole(3))
        );
        assert!(Difficulty::from_json(&json!(1e300), false).is_some_and(|d| d.0 > 0));
        assert_eq!(Difficulty::from_json(&json!(0), false), None);
        assert_eq!(
            Difficulty::from_json(&json!(f64::MIN_POSITIVE), true),
            Some(Difficulty(1))
        );
    }

    #[test]
    fn replies_are_what_bitcoin_pools_send() {
        let id = Id(json!(2));
        let v: Value = serde_json::from_str(&subscribed(&id, "ab12", &[1, 2, 3, 4])).unwrap();
        assert_eq!(v["result"][1], json!("01020304"));
        assert_eq!(v["result"][2], json!(4));
        assert_eq!(v["result"][0][1][0], json!("mining.notify"));
        let v: Value = serde_json::from_str(&configured(
            &id,
            &["version-rolling".into(), "minimum-difficulty".into()],
            Some(0x1fff_e000),
        ))
        .unwrap();
        assert_eq!(v["result"]["version-rolling"], json!(true));
        assert_eq!(v["result"]["version-rolling.mask"], json!("1fffe000"));
        assert_eq!(v["result"]["minimum-difficulty"], json!(false));
        // Not offered when the miner's mask and ours share no bit.
        let v: Value =
            serde_json::from_str(&configured(&id, &["version-rolling".into()], None)).unwrap();
        assert_eq!(v["result"]["version-rolling"], json!(false));
    }
}
