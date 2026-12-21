//! A simulated mining machine for the ASIC lanes' tests, written from the
//! stratum messages alone, as ASIC firmware does it: it doesn't use the
//! pool's `parent` module, so a mistake there can't hide behind the same
//! mistake here.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use keystead_common::Hash256;
use keystead_pow_algos::scrypt_1024_1_1;
use primitive_types::U256;
use serde_json::{json, Value};

/// A mining machine's connection.
pub struct Machine {
    pub reader: BufReader<TcpStream>,
    pub writer: TcpStream,
    pub user: String,
    pub extranonce1: Vec<u8>,
    pub mask: u32,
    /// The last difficulty the pool sent.
    pub difficulty: Option<f64>,
}

/// A job as the machine reads it from `mining.notify`.
#[derive(Clone, Debug)]
pub struct Notified {
    pub job: String,
    pub prev_words: Vec<u8>,
    pub coinb1: Vec<u8>,
    pub coinb2: Vec<u8>,
    pub branch: Vec<Vec<u8>>,
    pub version: u32,
    pub nbits: u32,
    pub ntime: u32,
}

pub fn sha256d(data: &[u8]) -> [u8; 32] {
    Hash256::sha256d(data).0
}

impl Machine {
    pub fn connect(port: u16, user: &str) -> Machine {
        Machine::connect_with(port, user, "x")
    }

    /// As [`Machine::connect`], with this password (parent payout addresses).
    pub fn connect_with(port: u16, user: &str, password: &str) -> Machine {
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
        let mut m = Machine {
            writer: stream.try_clone().unwrap(),
            reader: BufReader::new(stream),
            user: user.into(),
            extranonce1: Vec::new(),
            mask: 0,
            difficulty: None,
        };
        // As Antminer firmware starts: configure, subscribe, authorize.
        m.send(json!({"id":1,"method":"mining.configure","params":[["version-rolling"],{"version-rolling.mask":"ffffffff","version-rolling.min-bit-count":2}]}));
        let reply = m.reply(1);
        assert_eq!(reply["result"]["version-rolling"], true, "{reply}");
        m.mask = u32::from_str_radix(
            reply["result"]["version-rolling.mask"].as_str().unwrap(),
            16,
        )
        .unwrap();
        m.send(json!({"id":2,"method":"mining.subscribe","params":["test-asic/1.0"]}));
        let reply = m.reply(2);
        m.extranonce1 = hex::decode(reply["result"][1].as_str().unwrap()).unwrap();
        assert_eq!(reply["result"][2], 4);
        m.send(json!({"id":3,"method":"mining.authorize","params":[user, password]}));
        assert_eq!(m.reply(3)["result"], true);
        m
    }

    pub fn send(&mut self, v: Value) {
        self.writer.write_all(format!("{v}\n").as_bytes()).unwrap();
    }

    pub fn line(&mut self) -> Value {
        let mut text = String::new();
        self.reader.read_line(&mut text).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap_or_else(|_| panic!("not JSON: {text:?}"));
        if v["method"] == "mining.set_difficulty" {
            self.difficulty = v["params"][0].as_f64();
        }
        v
    }

    /// The reply to request `id`, skipping the pool's notices.
    pub fn reply(&mut self, id: u64) -> Value {
        loop {
            let v = self.line();
            if v["id"] == json!(id) {
                return v;
            }
        }
    }

    /// The next job, skipping anything else.
    pub fn job(&mut self) -> Notified {
        loop {
            let v = self.line();
            if v["method"] == "mining.notify" {
                let p = &v["params"];
                let hex32 = |i: usize| u32::from_str_radix(p[i].as_str().unwrap(), 16).unwrap();
                return Notified {
                    job: p[0].as_str().unwrap().into(),
                    prev_words: hex::decode(p[1].as_str().unwrap()).unwrap(),
                    coinb1: hex::decode(p[2].as_str().unwrap()).unwrap(),
                    coinb2: hex::decode(p[3].as_str().unwrap()).unwrap(),
                    branch: p[4]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|b| hex::decode(b.as_str().unwrap()).unwrap())
                        .collect(),
                    version: hex32(5),
                    nbits: hex32(6),
                    ntime: hex32(7),
                };
            }
        }
    }

    /// The header for these extranonce2, nonce and rolled bits, rebuilt as
    /// firmware does: the coinbase from its parts, the Merkle root up the
    /// branch, the previous hash's words turned back.
    pub fn header(&self, job: &Notified, en2: [u8; 4], nonce: u32, bits: u32) -> [u8; 80] {
        let mut coinbase = job.coinb1.clone();
        coinbase.extend_from_slice(&self.extranonce1);
        coinbase.extend_from_slice(&en2);
        coinbase.extend_from_slice(&job.coinb2);
        let mut root = sha256d(&coinbase);
        for b in &job.branch {
            let mut both = root.to_vec();
            both.extend_from_slice(b);
            root = sha256d(&both);
        }
        let version = (job.version & !self.mask) | (bits & self.mask);
        let mut h = [0u8; 80];
        h[..4].copy_from_slice(&version.to_le_bytes());
        for (i, w) in job.prev_words.chunks(4).enumerate() {
            for (j, b) in w.iter().rev().enumerate() {
                h[4 + i * 4 + j] = *b;
            }
        }
        h[36..68].copy_from_slice(&root);
        h[68..72].copy_from_slice(&job.ntime.to_le_bytes());
        h[72..76].copy_from_slice(&job.nbits.to_le_bytes());
        h[76..80].copy_from_slice(&nonce.to_le_bytes());
        h
    }

    /// The previous hash a job's header carries (its words turned back).
    /// A standalone parent carries KSTD's previous block there.
    pub fn prev(job: &Notified) -> [u8; 32] {
        let mut out = [0u8; 32];
        for (i, w) in job.prev_words.chunks(4).enumerate() {
            for (j, b) in w.iter().rev().enumerate() {
                out[i * 4 + j] = *b;
            }
        }
        out
    }

    /// Finds a nonce whose header meets `target` (read little-endian).
    pub fn grind(
        &self,
        job: &Notified,
        scrypt: bool,
        en2: [u8; 4],
        bits: u32,
        target: U256,
    ) -> u32 {
        for nonce in 0..u32::MAX {
            let h = self.header(job, en2, nonce, bits);
            let hash = if scrypt {
                scrypt_1024_1_1(&h)
            } else {
                sha256d(&h)
            };
            if U256::from_little_endian(&hash) <= target {
                return nonce;
            }
        }
        unreachable!()
    }

    pub fn submit(
        &mut self,
        id: u64,
        job: &Notified,
        en2: [u8; 4],
        nonce: u32,
        bits: u32,
    ) -> Value {
        let params = json!([
            self.user,
            job.job,
            hex::encode(en2),
            format!("{:08x}", job.ntime),
            format!("{nonce:08x}"),
            format!("{bits:08x}"),
        ]);
        self.send(json!({"id": id, "method": "mining.submit", "params": params}));
        self.reply(id)
    }
}

pub fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}
