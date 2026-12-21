//! `announce-key` and `announce-sign`: the team's announcement key, and
//! signed announcements (updates-and-vaults.md Part 1 §1). Run both on an
//! offline machine; only the printed JSON and public key leave it.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use ed25519_dalek::SigningKey;
use keystead_wallet_core::announcement::{self, Announcement, Level};
use keystead_wallet_core::private_file::{create_new_private, is_private};
use zeroize::Zeroizing;

#[derive(Subcommand)]
pub enum KeyCommand {
    /// Make a new announcement key. The secret goes to --out (a new,
    /// user-only file); the public key is printed for the app.
    New {
        #[arg(long)]
        out: PathBuf,
    },
}

pub fn key(command: KeyCommand) -> Result<()> {
    match command {
        KeyCommand::New { out } => new_key(&out),
    }
}

fn new_key(out: &Path) -> Result<()> {
    let key = announcement::new_key().context("the OS random source failed")?;
    let mut file = match create_new_private(out) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            bail!(
                "{} already exists; refusing to overwrite a key",
                out.display()
            )
        }
        Err(e) => return Err(e).with_context(|| format!("creating {}", out.display())),
    };
    let seed = Zeroizing::new(key.to_bytes());
    let secret = Zeroizing::new(hex::encode(&seed[..]));
    writeln!(file, "{}", *secret)?;
    file.sync_all()?;
    println!(
        "public key: {}",
        hex::encode(key.verifying_key().to_bytes())
    );
    println!("secret written to {}", out.display());
    Ok(())
}

/// Reads a key file written by `announce-key new`: 64 hex digits.
fn read_key(path: &Path) -> Result<SigningKey> {
    match is_private(path) {
        Ok(true) => {}
        Ok(false) => eprintln!(
            "warning: {} can be opened by other accounts on this computer; keep the key in a user-only file",
            path.display()
        ),
        Err(e) => eprintln!(
            "warning: couldn't check who can open {} ({e})",
            path.display()
        ),
    }
    let mut text = Zeroizing::new(String::new());
    std::fs::File::open(path)
        .with_context(|| format!("opening {}", path.display()))?
        // A key file is 65 bytes; refuse to read anything much larger.
        .take(256)
        .read_to_string(&mut text)
        .with_context(|| format!("reading {}", path.display()))?;
    let mut seed = Zeroizing::new([0u8; 32]);
    hex::decode_to_slice(text.trim(), seed.as_mut())
        .with_context(|| format!("{} is not an announcement key", path.display()))?;
    Ok(SigningKey::from_bytes(&seed))
}

pub struct SignArgs {
    pub key: PathBuf,
    pub network: String,
    pub id: u64,
    pub level: String,
    pub text: String,
    pub issued: Option<u64>,
    pub expires: u64,
    pub min_version: Option<String>,
}

pub fn sign(args: SignArgs) -> Result<()> {
    let level = Level::from_name(&args.level).with_context(|| {
        format!(
            "--level must be info, important or critical, not `{}`",
            args.level
        )
    })?;
    let issued = match args.issued {
        Some(t) => t,
        None => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .context("the clock is before 1970")?
            .as_secs(),
    };
    let a = Announcement {
        network: args.network,
        id: args.id,
        level,
        text: args.text,
        issued,
        expires: args.expires,
        min_version: args.min_version,
    };
    // The same checks the app makes, before the key is even read.
    announcement::check_fields(&a)?;
    let key = read_key(&args.key)?;
    println!("{}", announcement::sign(&a, &key)?);
    eprintln!(
        "public key: {} (the app must have this one for {})",
        hex::encode(key.verifying_key().to_bytes()),
        a.network
    );
    Ok(())
}
