//! Getting the launch beacon's drand signature for block 1's template
//! (ADR 0126). Consensus checks the signature itself; here it is only
//! found: fetched from several drand mirrors once the round is due, or
//! pasted in by hand (`setlaunchbeacon`). A mirror is never trusted: what
//! it sends is kept only if it verifies against the hard-coded key.

use std::io::Read;
use std::time::Duration;

use keystead_consensus::beacon::{LaunchBeacon, SIGNATURE_LEN};

/// drand's public HTTP mirrors, tried in turn. Any one answering is
/// enough: the signature is checked, not the mirror.
pub const DRAND_MIRRORS: &[&str] = &[
    "https://api.drand.sh",
    "https://api2.drand.sh",
    "https://api3.drand.sh",
    "https://drand.cloudflare.com",
];
/// A round's reply is about 300 bytes; anything past this is refused.
const MAX_REPLY: u64 = 4_096;
const TIMEOUT: Duration = Duration::from_secs(10);

/// The signature in a drand `public/<round>` reply, if it is the beacon
/// round's and verifies.
pub fn from_reply(beacon: &LaunchBeacon, body: &str) -> Result<[u8; SIGNATURE_LEN], String> {
    let reply: serde_json::Value =
        serde_json::from_str(body).map_err(|_| "the reply isn't JSON".to_string())?;
    if reply["round"].as_u64() != Some(beacon.round) {
        return Err("the reply is for another round".into());
    }
    let hex_sig = reply["signature"]
        .as_str()
        .ok_or("the reply has no signature")?;
    from_hex(beacon, hex_sig)
}

/// A signature given as hex (by hand, or from a reply), if it verifies.
pub fn from_hex(beacon: &LaunchBeacon, hex_sig: &str) -> Result<[u8; SIGNATURE_LEN], String> {
    let bytes = hex::decode(hex_sig.trim()).map_err(|_| "the signature isn't hex".to_string())?;
    let sig: [u8; SIGNATURE_LEN] = bytes
        .try_into()
        .map_err(|_| format!("a drand signature is {SIGNATURE_LEN} bytes"))?;
    if !beacon.verify(&sig) {
        return Err(format!(
            "that isn't drand round {}'s signature (it doesn't verify)",
            beacon.round
        ));
    }
    Ok(sig)
}

/// The beacon round's signature from the first mirror that gives one that
/// verifies, and that mirror; otherwise what each said.
pub fn fetch(beacon: &LaunchBeacon) -> Result<([u8; SIGNATURE_LEN], &'static str), String> {
    let mut problems = Vec::new();
    for mirror in DRAND_MIRRORS {
        let url = format!(
            "{mirror}/{}/public/{}",
            hex::encode(beacon.chain_hash),
            beacon.round
        );
        let body = ureq::get(&url)
            .timeout(TIMEOUT)
            .call()
            .map_err(|e| e.to_string())
            .and_then(|reply| {
                let mut body = String::new();
                reply
                    .into_reader()
                    .take(MAX_REPLY)
                    .read_to_string(&mut body)
                    .map_err(|e| e.to_string())?;
                Ok(body)
            });
        match body.and_then(|b| from_reply(beacon, &b)) {
            Ok(sig) => return Ok((sig, mirror)),
            Err(e) => problems.push(format!("{mirror}: {e}")),
        }
    }
    Err(problems.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use keystead_consensus::beacon::MAINNET_LAUNCH_BEACON;

    const ROUND_1000: &str = "b44679b9a59af2ec876b1a6b1ad52ea9b1615fc3982b19576350f93447cb1125e342b73a8dd2bacbe47e4b6b63ed5e39";

    fn round_1000() -> LaunchBeacon {
        LaunchBeacon {
            round: 1000,
            ..MAINNET_LAUNCH_BEACON
        }
    }

    /// A reply as drand's API gives it is taken; one for another round, or
    /// with a signature that doesn't verify, or malformed, never is.
    #[test]
    fn only_a_reply_that_verifies_is_taken() {
        let reply = format!(
            r#"{{"round":1000,"randomness":"fe290beca10872ef2fb164d2aa4442de4566183ec51c56ff3cd603d930e54fdd","signature":"{ROUND_1000}"}}"#
        );
        let sig = from_reply(&round_1000(), &reply).unwrap();
        assert_eq!(hex::encode(sig), ROUND_1000);
        let other_round = reply.replace("\"round\":1000", "\"round\":1001");
        assert!(from_reply(&round_1000(), &other_round).is_err());
        let wrong = reply.replace("b44679", "b44678");
        assert!(from_reply(&round_1000(), &wrong).is_err());
        assert!(from_reply(&round_1000(), "not json").is_err());
        assert!(from_reply(&round_1000(), r#"{"round":1000}"#).is_err());
        // By hand: the same rules, spaces around it allowed.
        assert!(from_hex(&round_1000(), &format!("  {ROUND_1000}\n")).is_ok());
        assert!(from_hex(&round_1000(), &ROUND_1000[..94]).is_err());
        assert!(from_hex(&round_1000(), "zz").is_err());
        let mut mainnet = round_1000();
        mainnet.round = MAINNET_LAUNCH_BEACON.round;
        assert!(from_hex(&mainnet, ROUND_1000).is_err());
    }

    /// The real mirrors, for a past round (needs the internet, so not part
    /// of the normal run: `cargo test -p keystead-node launch_beacon --
    /// --ignored`).
    #[test]
    #[ignore = "needs the internet"]
    fn the_mirrors_give_a_past_round() {
        let (sig, mirror) = fetch(&round_1000()).unwrap();
        assert_eq!(hex::encode(sig), ROUND_1000, "{mirror}");
    }
}
