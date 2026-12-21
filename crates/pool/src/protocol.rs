//! The pool's stratum protocol: line-delimited JSON-RPC over TCP, in the
//! shape of stratum v1 (kstd-miner.md: "stratum v1 client"; v2 later, ADR
//! 0016 #5). Keystead's own job format, since a job is a Keystead header:
//!
//! ```text
//! → {"id":1,"method":"mining.subscribe","params":["kstd-miner/0.1","randomx"]}
//! ← {"id":1,"result":{"session":"…","algo":"randomx"},"error":null}
//! → {"id":2,"method":"mining.authorize","params":["kstd1…","rig-1"]}
//! ← {"id":2,"result":true,"error":null}
//! ← {"id":null,"method":"mining.notify","params":{"job":"…","algo":"randomx",
//!      "height":123,"header":"<header hex, nonce 0>","target":"<share target hex>",
//!      "clean":true}}
//! → {"id":3,"method":"mining.submit","params":["<job>","<nonce hex, 16>","<mix hex, KawPow only>"]}
//! ← {"id":3,"result":true,"error":null}
//! ```
//!
//! Every line from a miner is hostile input (engineering-rules.md): bounded to
//! [`MAX_LINE`] bytes before it is read as JSON, and every field checked
//! for type and size; anything else is refused with an error, never a
//! panic. A fuzz target runs [`parse_request`] (`fuzz/fuzz_targets/
//! pool_stratum.rs`).

use keystead_consensus::multi;
use serde_json::{json, Value};

/// The longest line a miner may send.
pub const MAX_LINE: usize = 4096;
/// The longest agent string kept, and worker name.
pub const MAX_AGENT: usize = 64;
pub const MAX_WORKER: usize = 32;
/// The longest request id echoed back (a number, or a string this long).
const MAX_ID: usize = 32;
/// Job ids are 8 hex characters.
pub const JOB_ID_LEN: usize = 8;

/// A request id: echoed back as sent, if it is a number or a short string.
#[derive(Clone, Debug, PartialEq)]
pub struct Id(pub Value);

#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Starts a session for one algorithm's lane.
    Subscribe { id: Id, agent: String, algo: u8 },
    /// Names the payout address (checked by the server) and a worker name.
    Authorize {
        id: Id,
        address: String,
        worker: String,
    },
    /// A share: the job, the nonce, and for KawPow the mix.
    Submit {
        id: Id,
        job: String,
        nonce: u64,
        mix: Option<[u8; 32]>,
    },
    /// Keeps an idle connection open.
    Ping { id: Id },
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProtocolError {
    #[error("the line is longer than {MAX_LINE} bytes")]
    TooLong,
    #[error("not a JSON-RPC request")]
    NotRequest,
    #[error("unknown method")]
    UnknownMethod,
    #[error("bad parameters: {0}")]
    BadParams(&'static str),
}

impl ProtocolError {
    /// The stratum error code sent back.
    pub fn code(&self) -> i64 {
        match self {
            ProtocolError::UnknownMethod => -32601,
            ProtocolError::BadParams(_) => -32602,
            _ => -32600,
        }
    }
}

/// Text from a miner as kept: control and bidirectional characters dropped,
/// at most `max` characters (it is shown on the pool's pages and logs).
pub fn clean_text(text: &str, max: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !is_bidi(*c))
        .take(max)
        .collect()
}

fn is_bidi(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}')
}

pub(crate) fn id_of(v: &Value) -> Result<Id, ProtocolError> {
    match v {
        Value::Null => Ok(Id(Value::Null)),
        Value::Number(n) if n.is_u64() || n.is_i64() => Ok(Id(v.clone())),
        Value::String(s) if s.len() <= MAX_ID => Ok(Id(v.clone())),
        _ => Err(ProtocolError::BadParams("id")),
    }
}

pub(crate) fn str_at<'a>(
    params: &'a [Value],
    i: usize,
    what: &'static str,
    max: usize,
) -> Result<&'a str, ProtocolError> {
    let s = params
        .get(i)
        .and_then(Value::as_str)
        .ok_or(ProtocolError::BadParams(what))?;
    if s.len() > max {
        return Err(ProtocolError::BadParams(what));
    }
    Ok(s)
}

pub(crate) fn hex_fixed<const N: usize>(
    text: &str,
    what: &'static str,
) -> Result<[u8; N], ProtocolError> {
    if text.len() != N * 2 {
        return Err(ProtocolError::BadParams(what));
    }
    let bytes = hex::decode(text).map_err(|_| ProtocolError::BadParams(what))?;
    bytes.try_into().map_err(|_| ProtocolError::BadParams(what))
}

/// Reads one line from a miner (without its newline).
pub fn parse_request(line: &[u8]) -> Result<Request, ProtocolError> {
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
            let algo_name = str_at(params, 1, "algorithm", 16)?;
            let algo =
                multi::algo_by_name(algo_name).ok_or(ProtocolError::BadParams("algorithm"))?;
            Ok(Request::Subscribe {
                id,
                agent: clean_text(agent, MAX_AGENT),
                algo,
            })
        }
        "mining.authorize" => {
            let address = str_at(params, 0, "address", 128)?;
            let worker = params.get(1).and_then(Value::as_str).unwrap_or("");
            if worker.len() > 128 {
                return Err(ProtocolError::BadParams("worker"));
            }
            Ok(Request::Authorize {
                id,
                address: address.to_string(),
                worker: clean_text(worker, MAX_WORKER),
            })
        }
        "mining.submit" => {
            let job = str_at(params, 0, "job", JOB_ID_LEN)?;
            if job.len() != JOB_ID_LEN || !job.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(ProtocolError::BadParams("job"));
            }
            let nonce =
                u64::from_be_bytes(hex_fixed::<8>(str_at(params, 1, "nonce", 16)?, "nonce")?);
            let mix = match params.get(2) {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(hex_fixed::<32>(s, "mix")?),
                Some(_) => return Err(ProtocolError::BadParams("mix")),
            };
            Ok(Request::Submit {
                id,
                job: job.to_ascii_lowercase(),
                nonce,
                mix,
            })
        }
        "mining.ping" => Ok(Request::Ping { id }),
        _ => Err(ProtocolError::UnknownMethod),
    }
}

/// A job as sent to miners.
pub struct JobNotice<'a> {
    pub job: &'a str,
    pub algo: u8,
    pub height: u64,
    pub header: &'a [u8],
    pub target: [u8; 32],
    pub clean: bool,
}

pub fn notify(n: &JobNotice<'_>) -> String {
    json!({
        "id": null,
        "method": "mining.notify",
        "params": {
            "job": n.job,
            "algo": multi::algo_name(n.algo).unwrap_or("?"),
            "height": n.height,
            "header": hex::encode(n.header),
            "target": hex::encode(n.target),
            "clean": n.clean,
        }
    })
    .to_string()
}

pub fn result(id: &Id, value: Value) -> String {
    json!({"id": id.0, "result": value, "error": null}).to_string()
}

pub fn error(id: &Id, code: i64, message: &str) -> String {
    json!({"id": id.0, "result": null, "error": [code, message, null]}).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_four_requests_read_back() {
        let r = parse_request(
            br#"{"id":1,"method":"mining.subscribe","params":["kstd-miner/0.1","randomx"]}"#,
        )
        .unwrap();
        assert_eq!(
            r,
            Request::Subscribe {
                id: Id(json!(1)),
                agent: "kstd-miner/0.1".into(),
                algo: multi::RANDOMX
            }
        );
        let line = "{\"id\":\"a\",\"method\":\"mining.authorize\",\"params\":[\"kstd1abc\",\"rig\\u202e-1\"]}";
        let r = parse_request(line.as_bytes()).unwrap();
        assert_eq!(
            r,
            Request::Authorize {
                id: Id(json!("a")),
                address: "kstd1abc".into(),
                worker: "rig-1".into()
            }
        );
        let mix = "ab".repeat(32);
        let line = format!(
            r#"{{"id":3,"method":"mining.submit","params":["0000000A","00000000000000ff","{mix}"]}}"#
        );
        let r = parse_request(line.as_bytes()).unwrap();
        assert_eq!(
            r,
            Request::Submit {
                id: Id(json!(3)),
                job: "0000000a".into(),
                nonce: 255,
                mix: Some([0xab; 32])
            }
        );
        assert_eq!(
            parse_request(br#"{"id":4,"method":"mining.ping"}"#).unwrap(),
            Request::Ping { id: Id(json!(4)) }
        );
    }

    #[test]
    fn hostile_lines_are_refused_never_a_panic() {
        let long = vec![b' '; MAX_LINE + 1];
        assert_eq!(parse_request(&long), Err(ProtocolError::TooLong));
        for (line, want) in [
            (&b"not json"[..], ProtocolError::NotRequest),
            (b"[1,2]", ProtocolError::NotRequest),
            (br#"{"id":1}"#, ProtocolError::NotRequest),
            (br#"{"id":1,"method":"x"}"#, ProtocolError::UnknownMethod),
            (
                br#"{"id":[1],"method":"mining.ping"}"#,
                ProtocolError::BadParams("id"),
            ),
            (
                br#"{"id":1,"method":"mining.subscribe","params":["a","sha512"]}"#,
                ProtocolError::BadParams("algorithm"),
            ),
            (
                br#"{"id":1,"method":"mining.submit","params":["0000000g","00","x"]}"#,
                ProtocolError::BadParams("job"),
            ),
            (
                br#"{"id":1,"method":"mining.submit","params":["00000000","00"]}"#,
                ProtocolError::BadParams("nonce"),
            ),
            (
                br#"{"id":1,"method":"mining.submit","params":["00000000","0000000000000000",5]}"#,
                ProtocolError::BadParams("mix"),
            ),
            (
                br#"{"id":1,"method":"mining.authorize","params":{"a":1}}"#,
                ProtocolError::BadParams("params"),
            ),
        ] {
            assert_eq!(
                parse_request(line),
                Err(want),
                "{}",
                String::from_utf8_lossy(line)
            );
        }
    }

    #[test]
    fn replies_are_one_json_line_each() {
        let n = notify(&JobNotice {
            job: "00000001",
            algo: multi::KAWPOW,
            height: 7,
            header: &[1, 2],
            target: [0xff; 32],
            clean: true,
        });
        let v: Value = serde_json::from_str(&n).unwrap();
        assert_eq!(v["params"]["algo"], "kawpow");
        assert_eq!(v["params"]["header"], "0102");
        assert!(!n.contains('\n'));
        let e = error(&Id(json!(9)), -32602, "bad");
        assert_eq!(
            serde_json::from_str::<Value>(&e).unwrap()["error"][0],
            -32602
        );
    }

    proptest::proptest! {
        /// Any bytes: refused or read, never a panic; nothing over the limit
        /// is read (the fuzz target goes further, under WSL).
        #[test]
        fn any_line_is_safe(data in proptest::collection::vec(proptest::num::u8::ANY, 0..600)) {
            let r = parse_request(&data);
            proptest::prop_assert!(data.len() <= MAX_LINE || r == Err(ProtocolError::TooLong));
        }

        /// Plausible requests with hostile fields.
        #[test]
        fn hostile_fields_are_bounded(
            method in "mining\\.(subscribe|authorize|submit|ping)",
            a in "\\PC{0,300}",
            b in "\\PC{0,300}",
        ) {
            let line = serde_json::json!({"id": 1, "method": method, "params": [a, b]}).to_string();
            if let Ok(Request::Authorize { worker, .. }) = parse_request(line.as_bytes()) {
                proptest::prop_assert!(worker.chars().count() <= MAX_WORKER);
            }
            if let Ok(Request::Subscribe { agent, .. }) = parse_request(line.as_bytes()) {
                proptest::prop_assert!(agent.chars().count() <= MAX_AGENT);
            }
        }
    }
}
