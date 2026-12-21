//! `kstd-keytool`: offline key utilities for the chain-core phase.
//!
//! Secret keys are written to files and never printed. Run `fund-keys` for
//! mainnet on an offline machine and move each `.secret` file to a separate
//! location: a multisig whose keys sit in one folder is a single key.
//!
//! The official channels' team key (WIRING.md, "Chat: official channels"):
//! `team-key new` makes it (run offline; its public half goes into
//! `keystead_wire::room::team_keys`), `team-sign` and `team-hide` sign a
//! post or a hide with it and print the signed message in hex, which
//! `kstd-channel-publish` posts to relays from an online machine. Nothing
//! here touches the network.
//!
//! `stake` (test networks): builds and signs a transaction making stakes
//! from a key file's coins, for headless testing of staking and finality;
//! the coins come in from `kstd-cli listunspent` and the transaction goes
//! out through `kstd-cli sendrawtransaction`.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use ed25519_dalek::SigningKey;
use keystead_common::{Encode, Hash256};
use keystead_consensus::tx::MAX_MULTISIG_KEYS;
use keystead_consensus::{Network, SpendCondition};
use keystead_wallet_core::service_key::{self, ServiceKey, ServiceKeyError};
use keystead_wallet_core::{address_for, SecretKey};
use keystead_wire::room::{self, Body, Draft, Room, RoomMessage, REGTEST_TEAM_TEST_PHRASE};
use zeroize::Zeroizing;

// In a folder of its own: a file directly in `src/bin` would be built as
// a binary of its own.
#[path = "keytool/announce.rs"]
mod announce;
/// `node-record`: a helper node's register, update or retire record.
#[path = "keytool/node_record.rs"]
mod node_record;
#[path = "keytool/stake.rs"]
mod stake;

#[derive(Parser)]
#[command(name = "kstd-keytool", about = "Keystead key utilities")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Generate one key and print its address. The secret goes to --out.
    NewKey {
        #[arg(long, default_value = "regtest")]
        network: String,
        /// File to write the secret key to. Must not exist.
        #[arg(long)]
        out: PathBuf,
    },
    /// A new helper node key (`kstd-node --service-node`), written
    /// encrypted under a password (ADR 0109 #75): from
    /// KSTD_SERVICE_KEY_PASSWORD if set, else asked twice at the terminal.
    /// Prints the node key and its address. Mainnet takes only this kind.
    NewNodeKey {
        #[arg(long, default_value = "regtest")]
        network: String,
        /// File to write the encrypted key to. Must not exist.
        #[arg(long)]
        out: PathBuf,
    },
    /// Encrypt an existing plain helper node key file (from `new-key`) into
    /// a new file, under a password as `new-node-key` takes it. The plain
    /// file is left as it is: remove it yourself once the new one works.
    EncryptNodeKey {
        #[arg(long, default_value = "regtest")]
        network: String,
        /// The plain key file (64 hex digits). Only read.
        #[arg(long)]
        plain: PathBuf,
        /// File to write the encrypted key to. Must not exist.
        #[arg(long)]
        out: PathBuf,
    },
    /// Generate the dev-fund and liquidity-pool multisig keys for a network.
    FundKeys {
        #[arg(long)]
        network: String,
        /// Directory for the `.secret` files (not needed for regtest).
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long, default_value_t = 2)]
        threshold: u8,
        #[arg(long, default_value_t = 3)]
        keys: u8,
    },
    /// The team's announcement key (offline machine only).
    AnnounceKey {
        #[command(subcommand)]
        command: announce::KeyCommand,
    },
    /// Sign an announcement and print its JSON, to publish next to the
    /// update manifest. Refuses text the app would drop.
    AnnounceSign {
        /// The key file from `announce-key new`.
        #[arg(long)]
        key: PathBuf,
        #[arg(long)]
        network: String,
        /// Higher than every earlier announcement's on this network.
        #[arg(long)]
        id: u64,
        /// info, important or critical.
        #[arg(long)]
        level: String,
        #[arg(long)]
        text: String,
        /// Unix seconds; now if left out.
        #[arg(long)]
        issued: Option<u64>,
        /// Unix seconds, at most 180 days after issued.
        #[arg(long)]
        expires: u64,
        /// Shown only to versions older than this (1.2.3).
        #[arg(long)]
        min_version: Option<String>,
    },
    /// The official channels' team key.
    TeamKey {
        #[command(subcommand)]
        action: TeamKeyAction,
    },
    /// Sign a team post for one channel; prints the signed message in hex.
    TeamSign {
        /// The team key file (from `team-key new`).
        #[arg(long)]
        key: PathBuf,
        #[arg(long)]
        network: String,
        /// dev (Keystead Developers), general, ideas or requests.
        #[arg(long)]
        channel: String,
        #[arg(long)]
        text: String,
    },
    /// Test networks: make a finality key's seed file (32 random bytes) and
    /// print the key. Give the file to `stake --finality-seed` and to
    /// `kstd-node --finality-seed`, which signs that key's finality votes.
    NewFinalitySeed {
        #[arg(long, default_value = "regtest")]
        network: String,
        /// File to write the seed to. Must not exist.
        #[arg(long)]
        out: PathBuf,
    },
    /// Test networks: make stakes without the wallet app, to test staking,
    /// voting and finality headless. Prints a signed transaction in hex for
    /// `kstd-cli sendrawtransaction`; nothing is sent from here.
    ///
    /// The stakes are owned by --key's address and pay their rewards there.
    /// Their block votes are signed by whichever node runs
    /// `kstd-node --service-node` with the key whose public half is --voter.
    /// Regtest walk-through: docs/testing/regtest-staking.md.
    Stake {
        #[arg(long, default_value = "regtest")]
        network: String,
        /// The key file paying (from `new-key`): its coins fund the stakes,
        /// and its address owns them.
        #[arg(long)]
        key: PathBuf,
        /// That address's coins: save `kstd-cli listunspent <address>` to a
        /// file and give it here. Only spendable ordinary coins are used.
        #[arg(long)]
        coins: PathBuf,
        /// The public key (66 hex digits) that signs the stakes' block
        /// votes: a helper node's, as `new-key` printed it.
        #[arg(long)]
        voter: String,
        /// A finality key's seed file. Keep it: these stakes' finality
        /// signatures need it (`kstd-node --finality-seed`). Give it once
        /// for one key on every stake, or once per stake for a key each:
        /// each key is one finality validator, and finality needs at least
        /// 3 (regtest).
        #[arg(long = "finality-seed", required = true)]
        finality_seeds: Vec<PathBuf>,
        /// Make a new seed at each --finality-seed first (refused if a file
        /// exists). Without it the files must already exist.
        #[arg(long)]
        new_finality_seed: bool,
        /// How many stakes to make (regtest's voting starts at 3).
        #[arg(long, default_value_t = 3)]
        count: u32,
        /// KSTD in each stake (at least the network's minimum, 10).
        #[arg(long, default_value = "10")]
        amount: String,
        /// Fee rate in base units per byte (default 2; the node's floor is 1).
        #[arg(long)]
        fee_rate: Option<u64>,
    },
    /// Register, update or retire a helper node (test networks): builds
    /// and signs one transaction carrying the record, signed by the node's
    /// key file, paid from --key's coins; prints it in hex for
    /// `kstd-cli sendrawtransaction`. Registering needs the node's own
    /// stake under its key first (`stake --voter`).
    NodeRecord {
        #[arg(long, default_value = "regtest")]
        network: String,
        /// register, update or retire.
        #[arg(long)]
        action: String,
        /// The key file paying the fee; its address takes the change.
        #[arg(long)]
        key: Option<PathBuf>,
        /// That address's coins: save `kstd-cli listunspent <address>`.
        #[arg(long)]
        coins: Option<PathBuf>,
        /// The helper node's key file (the one `kstd-node --service-node`
        /// reads): it signs the record. If it is encrypted, its password
        /// comes from KSTD_SERVICE_KEY_PASSWORD or is asked for.
        #[arg(long)]
        node_key: Option<PathBuf>,
        /// Two machines, step 1, where the node key is: sign only the
        /// record, for a transaction spending this coin (txid:vout) first;
        /// prints the record in hex. No --key or --coins.
        #[arg(long, conflicts_with = "signed_record")]
        anchor: Option<String>,
        /// Two machines, step 2, where the paying key is: build the
        /// transaction around a record signed with --anchor (that coin must
        /// be in --coins). No --node-key.
        #[arg(long)]
        signed_record: Option<String>,
        /// The chain's height now (`kstd-cli getblockcount`): the record is
        /// valid for a voter period from it.
        #[arg(long)]
        height: u64,
        /// 1 for a first register; one more than the node's last record
        /// for an update or retire (`kstd-cli getservicenodes`).
        #[arg(long, default_value_t = 1)]
        seq: u32,
        /// Percent of each delegated vote's reward, 0 to 10.
        #[arg(long, default_value = "0")]
        commission: String,
        /// Where the commission is paid (a KSTD address).
        #[arg(long)]
        reward_address: Option<String>,
        /// The name shown to people choosing a helper (at most 64 bytes).
        #[arg(long, default_value = "")]
        name: String,
        /// Service bits (opaque to consensus).
        #[arg(long, default_value_t = 0)]
        services: u32,
        /// Fee rate in base units per byte (default 2).
        #[arg(long)]
        fee_rate: Option<u64>,
    },
    /// Sign "hide this post" for one channel; prints the signed message in hex.
    TeamHide {
        /// The team key file (from `team-key new`).
        #[arg(long)]
        key: PathBuf,
        #[arg(long)]
        network: String,
        /// The channel the post is in: dev, general, ideas or requests.
        #[arg(long)]
        channel: String,
        /// The post's ID, in hex (as the app or `team-sign` shows it).
        #[arg(long)]
        post: String,
    },
}

#[derive(Subcommand)]
enum TeamKeyAction {
    /// Make a new team key. Run offline. The secret goes to --out; its
    /// public half is printed.
    New {
        /// File to write the secret key to. Must not exist.
        #[arg(long)]
        out: PathBuf,
    },
    /// Write regtest's public test key (worthless, regtest only) to --out,
    /// to post as the team on a local chain.
    Regtest {
        #[arg(long)]
        out: PathBuf,
    },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::NewKey { network, out } => new_key(&network, &out),
        Command::NewNodeKey { network, out } => new_node_key(&network, &out),
        Command::EncryptNodeKey {
            network,
            plain,
            out,
        } => encrypt_node_key(&network, &plain, &out),
        Command::FundKeys {
            network,
            out,
            threshold,
            keys,
        } => fund_keys(&network, out.as_deref(), threshold, keys),
        Command::AnnounceKey { command } => announce::key(command),
        Command::AnnounceSign {
            key,
            network,
            id,
            level,
            text,
            issued,
            expires,
            min_version,
        } => announce::sign(announce::SignArgs {
            key,
            network,
            id,
            level,
            text,
            issued,
            expires,
            min_version,
        }),
        Command::NewFinalitySeed { network, out } => stake::new_finality_seed(&network, &out),
        Command::Stake {
            network,
            key,
            coins,
            voter,
            finality_seeds,
            new_finality_seed,
            count,
            amount,
            fee_rate,
        } => stake::stake(stake::StakeArgs {
            network: &network,
            key: &key,
            coins: &coins,
            voter: &voter,
            finality_seeds: &finality_seeds,
            new_finality_seed,
            count,
            amount: &amount,
            fee_rate,
        }),
        Command::NodeRecord {
            network,
            action,
            key,
            coins,
            node_key,
            anchor,
            signed_record,
            height,
            seq,
            commission,
            reward_address,
            name,
            services,
            fee_rate,
        } => node_record::node_record(node_record::NodeRecordArgs {
            network: &network,
            action: &action,
            key: key.as_deref(),
            coins: coins.as_deref(),
            node_key: node_key.as_deref(),
            anchor: anchor.as_deref(),
            signed_record: signed_record.as_deref(),
            height,
            seq,
            commission: &commission,
            reward_address: reward_address.as_deref(),
            name: &name,
            services,
            fee_rate,
        }),
        Command::TeamKey { action } => match action {
            TeamKeyAction::New { out } => team_key_new(&out),
            TeamKeyAction::Regtest { out } => team_key_regtest(&out),
        },
        Command::TeamSign {
            key,
            network,
            channel,
            text,
        } => {
            let text = room::clean_text(&text).map_err(|e| anyhow::anyhow!("{e}"))?;
            team_message(&key, &network, &channel, Body::Post { text })
        }
        Command::TeamHide {
            key,
            network,
            channel,
            post,
        } => {
            let post = <[u8; 32]>::try_from(hex::decode(post.trim())?.as_slice())
                .map_err(|_| anyhow::anyhow!("a post ID is 64 hex characters"))?;
            team_message(&key, &network, &channel, Body::Hide { post })
        }
    }
}

fn parse_network(name: &str) -> Result<Network> {
    Network::from_name(name).with_context(|| format!("unknown network `{name}`"))
}

fn new_key(network: &str, out: &Path) -> Result<()> {
    let params = parse_network(network)?.params();
    let key = SecretKey::generate()?;
    write_secret(out, &key)?;
    let condition = SpendCondition::single(key.public_key());
    println!("address: {}", address_for(&condition.lock_hash(), params)?);
    println!("pubkey:  {}", hex::encode(key.public_key()));
    println!("secret written to {}", out.display());
    Ok(())
}

/// A new encrypted node key file's password: the environment's, or typed
/// twice at the terminal.
fn new_node_key_password() -> Result<Zeroizing<String>> {
    if std::env::var_os(service_key::PASSWORD_ENV).is_some() {
        return Ok(service_key::password_from_env_or_terminal("")?);
    }
    let first = service_key::password_from_terminal("New password for the node key file: ")?;
    let second = service_key::password_from_terminal("The same password again: ")?;
    if first != second {
        return Err(ServiceKeyError::PasswordMismatch.into());
    }
    Ok(first)
}

fn print_node_key(network: Network, public: &[u8; 33], out: &Path) -> Result<()> {
    let condition = SpendCondition::single(*public);
    println!("node key: {}", hex::encode(public));
    println!(
        "address:  {} (the node key's own: never name it as --reward-address)",
        address_for(&condition.lock_hash(), network.params())?
    );
    println!("encrypted key written to {}", out.display());
    println!(
        "Start the helper with `kstd-node --service-node {}`; it takes the password from {} or asks for it at start.",
        out.display(),
        service_key::PASSWORD_ENV
    );
    Ok(())
}

fn new_node_key(network: &str, out: &Path) -> Result<()> {
    let network = parse_network(network)?;
    let password = new_node_key_password()?;
    let key = ServiceKey::create_encrypted(out, network, &password)?;
    print_node_key(network, &key.public_key(), out)
}

fn encrypt_node_key(network: &str, plain: &Path, out: &Path) -> Result<()> {
    let network = parse_network(network)?;
    let password = new_node_key_password()?;
    let public = ServiceKey::encrypt_plain_file(plain, out, network, &password)
        .with_context(|| format!("encrypting {}", plain.display()))?;
    print_node_key(network, &public, out)?;
    println!(
        "The plain file {} is unchanged. Once the helper starts with the new file, delete the plain one yourself (and any copies or backups of it): until then it still holds the key unencrypted.",
        plain.display()
    );
    Ok(())
}

fn fund_keys(network: &str, out: Option<&Path>, threshold: u8, count: u8) -> Result<()> {
    let network = parse_network(network)?;
    let params = network.params();
    // Check before generating anything, so a bad argument cannot leave
    // orphaned secret files behind.
    if threshold == 0 || threshold > count || usize::from(count) > MAX_MULTISIG_KEYS {
        bail!("need 1 <= threshold <= keys <= {MAX_MULTISIG_KEYS}");
    }
    for fund in ["dev-fund", "liquidity-pool"] {
        let mut pubkeys = Vec::new();
        for i in 1..=count {
            let key = if network == Network::Regtest {
                // Regtest coins are worthless, so its fund keys are public:
                // anyone can derive them and test spending fund outputs.
                regtest_key(fund, i)?
            } else {
                let dir = out.context("--out is required for testnet and mainnet")?;
                let dir = dir.join(network.name());
                fs::create_dir_all(&dir)?;
                let key = SecretKey::generate()?;
                write_secret(&dir.join(format!("{fund}-key-{i}.secret")), &key)?;
                key
            };
            pubkeys.push(key.public_key());
        }
        let condition = SpendCondition::multisig(threshold, pubkeys)
            .map_err(|e| anyhow::anyhow!("invalid multisig parameters: {e}"))?;
        let lock = condition.lock_hash();
        println!("[{} {fund}]", network.name());
        println!("  type:      {threshold}-of-{count} multisig");
        println!("  address:   {}", address_for(&lock, params)?);
        println!("  lock_hash: {}", hex::encode(lock.0));
        for (i, pk) in condition.pubkeys.iter().enumerate() {
            println!("  pubkey[{i}]: {}", hex::encode(pk));
        }
    }
    Ok(())
}

/// Public, deterministic regtest key: `SHA256("keystead regtest <fund> key <i>")`.
fn regtest_key(fund: &str, index: u8) -> Result<SecretKey> {
    let seed = Hash256::sha256(format!("keystead regtest {fund} key {index}").as_bytes());
    Ok(SecretKey::from_bytes(&seed.0)?)
}

fn team_key_new(out: &Path) -> Result<()> {
    let mut secret = Zeroizing::new([0u8; 32]);
    getrandom::getrandom(secret.as_mut())
        .map_err(|_| anyhow::anyhow!("the system's random number generator failed"))?;
    let key = SigningKey::from_bytes(&secret);
    write_secret_hex(out, &Zeroizing::new(hex::encode(secret.as_slice())))?;
    println!("team key:  {}", hex::encode(key.verifying_key().to_bytes()));
    println!("secret written to {}", out.display());
    // Windows: the file takes its folder's permissions (review of the
    // channels, L11), so say where it must live.
    #[cfg(windows)]
    eprintln!(
        "On Windows this file takes its folder's permissions: keep it in a folder only you can open, on an offline machine."
    );
    println!("Put the team key in keystead_wire::room::team_keys for its network.");
    Ok(())
}

/// The regtest test key: public and worthless (see
/// `REGTEST_TEAM_TEST_PHRASE`).
fn regtest_team_key() -> SigningKey {
    SigningKey::from_bytes(&Hash256::sha256(REGTEST_TEAM_TEST_PHRASE.as_bytes()).0)
}

fn team_key_regtest(out: &Path) -> Result<()> {
    let key = regtest_team_key();
    write_secret_hex(out, &Zeroizing::new(hex::encode(key.to_bytes())))?;
    println!(
        "regtest test key (public, worthless, regtest only) written to {}",
        out.display()
    );
    Ok(())
}

fn read_team_key(path: &Path) -> Result<SigningKey> {
    let text = Zeroizing::new(
        fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?,
    );
    let bytes = Zeroizing::new(
        hex::decode(text.trim()).with_context(|| format!("{} isn't a key file", path.display()))?,
    );
    let secret = Zeroizing::new(
        <[u8; 32]>::try_from(bytes.as_slice())
            .map_err(|_| anyhow::anyhow!("{} isn't a team key file", path.display()))?,
    );
    Ok(SigningKey::from_bytes(&secret))
}

/// Signs `body` for `channel` on `network` with the key in `key`, now,
/// and prints the message in hex (stdout) and what it says (stderr).
fn team_message(key: &Path, network: &str, channel: &str, body: Body) -> Result<()> {
    let network = parse_network(network)?;
    let room = Room::from_slug(channel)
        .with_context(|| format!("unknown channel `{channel}` (dev, general, ideas, requests)"))?;
    let key = read_team_key(key)?;
    let public = key.verifying_key().to_bytes();
    if public == regtest_team_key().verifying_key().to_bytes() && network != Network::Regtest {
        bail!("that is regtest's public test key: it signs for regtest only");
    }
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("this computer's clock is before 1970")?
        .as_secs();
    let message: RoomMessage = Draft {
        network,
        room,
        time,
        body,
    }
    .sign(&key);
    // The same check relays and wallets make (the team key aside, which
    // may not ship yet).
    let bytes = message.to_bytes();
    if let Err(e) = room::check(&bytes, network, Room::Team, time, None) {
        if e != room::RoomError::NotTeam {
            bail!("the message doesn't check: {e}");
        }
        eprintln!(
            "note: {} doesn't trust this key yet; wallets show the message once its public half is in team_keys",
            network.name()
        );
    }
    eprintln!("network: {}", network.name());
    eprintln!("channel: {}", room.slug());
    match &message.draft.body {
        Body::Post { text } => eprintln!("text:    {text}"),
        Body::Hide { post } => eprintln!("hides:   {}", hex::encode(post)),
        Body::Vote { .. } => {}
    }
    eprintln!("message: {}", hex::encode(message.id()));
    println!("{}", hex::encode(bytes));
    Ok(())
}

/// Writes a secret key to a new file, refusing to overwrite an existing one
/// (overwriting a key that already holds funds would destroy them).
fn write_secret(path: &Path, key: &SecretKey) -> Result<()> {
    write_secret_hex(path, &key.to_hex())
}

/// Writes a secret's hex to a new, owner-only file (as [`write_secret`]).
fn write_secret_hex(path: &Path, hex: &str) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    // Owner-only on Unix. On Windows the file inherits its folder's access
    // list, so keep key folders out of shared locations.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            bail!(
                "{} already exists; refusing to overwrite a key",
                path.display()
            )
        }
        Err(e) => return Err(e).with_context(|| format!("creating {}", path.display())),
    };
    writeln!(file, "{hex}")?;
    Ok(())
}

/// Unix only (this module isn't built on Windows): the plain key files the
/// keytool writes itself (`new-key`, the fund keys) are owner-only. The
/// encrypted node key files are checked in `service_key`'s tests.
#[cfg(all(test, unix))]
mod unix_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn key_files_are_written_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("node.secret");
        write_secret(&path, &SecretKey::from_bytes(&[0x11; 32]).unwrap()).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");
        // Never over an existing key.
        assert!(write_secret_hex(&path, &"22".repeat(32)).is_err());
    }
}
