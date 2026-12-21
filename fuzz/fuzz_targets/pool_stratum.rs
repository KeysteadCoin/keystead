//! The pool's stratum lines, as a miner sends them: hostile bytes.
//!
//! Properties: never panics; never reads a line over the limit; anything it
//! accepts keeps its fields within their bounds (worker names and agents
//! cleaned and short, job ids 8 hex characters).
#![no_main]

use keystead_pool::protocol::{
    parse_request, ProtocolError, Request, JOB_ID_LEN, MAX_AGENT, MAX_LINE, MAX_WORKER,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    match parse_request(data) {
        Err(ProtocolError::TooLong) => assert!(data.len() > MAX_LINE),
        Err(_) => {}
        Ok(_) if data.len() > MAX_LINE => panic!("read a line over the limit"),
        Ok(Request::Subscribe { agent, .. }) => {
            assert!(agent.chars().count() <= MAX_AGENT);
            assert!(!agent.chars().any(char::is_control));
        }
        Ok(Request::Authorize { address, worker, .. }) => {
            assert!(address.len() <= 128);
            assert!(worker.chars().count() <= MAX_WORKER);
            assert!(!worker.chars().any(char::is_control));
        }
        Ok(Request::Submit { job, .. }) => {
            assert_eq!(job.len(), JOB_ID_LEN);
            assert!(job.bytes().all(|b| b.is_ascii_hexdigit()));
        }
        Ok(Request::Ping { .. }) => {}
    }
});
