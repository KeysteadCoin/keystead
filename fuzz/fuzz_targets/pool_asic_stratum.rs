//! The pool's ASIC lanes: stratum lines as a mining machine sends them
//! (docs/plans/asic-lanes.md), hostile bytes; and the difficulty a machine
//! may suggest.
//!
//! Properties: never panics; never reads a line over the limit; anything it
//! accepts keeps its fields within bounds (agents cleaned and short, user
//! names bounded, job ids 8 hex characters, extensions at most 8 of at most
//! 32 characters); a suggested difficulty, if read, is positive and its
//! target never zero.
#![no_main]

use keystead_pool::asic_protocol::{parse_request, AsicRequest, Difficulty, JOB_ID_LEN, MAX_USER};
use keystead_pool::protocol::{ProtocolError, MAX_AGENT, MAX_LINE};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    match parse_request(data) {
        Err(ProtocolError::TooLong) => assert!(data.len() > MAX_LINE),
        Err(_) => {}
        Ok(_) if data.len() > MAX_LINE => panic!("read a line over the limit"),
        Ok(AsicRequest::Subscribe { agent, .. }) => {
            assert!(agent.chars().count() <= MAX_AGENT);
            assert!(!agent.chars().any(char::is_control));
        }
        Ok(AsicRequest::Authorize { user, .. }) => assert!(user.len() <= MAX_USER),
        Ok(AsicRequest::Configure { extensions, .. }) => {
            assert!(extensions.len() <= 8);
            assert!(extensions.iter().all(|e| e.chars().count() <= 32));
        }
        Ok(AsicRequest::SuggestDifficulty { difficulty, .. }) => {
            for scrypt in [false, true] {
                let d = Difficulty::from_json(&difficulty, scrypt);
                if let Some(d) = d {
                    assert!(d.0 >= 1);
                    assert!(!d.target().is_zero());
                }
            }
        }
        Ok(AsicRequest::ExtranonceSubscribe { .. }) => {}
        Ok(AsicRequest::Submit { job, .. }) => {
            assert_eq!(job.len(), JOB_ID_LEN);
            assert!(job.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }
});
