//! `kstd-channel-publish`: posts an official-channel team message to
//! relays. The message is signed offline with `kstd-keytool team-sign` or
//! `team-hide`, which print it in hex; this runs on an online machine and
//! never sees the team key. It only passes on what is already signed.
//!
//! It checks the message first (its network, that a team key this network
//! trusts signed it, the format and signature as wallets check them), posts
//! it to each relay named with the stamp the relay asks, then reads each
//! relay's rooms back to confirm the relay serves it (a relay without rooms
//! answers "stored" but keeps it where nobody can read it).
//!
//! ```text
//! kstd-channel-publish --network testnet \
//!     --relay 162.35.175.139:29333 --relay 162.35.171.77:29333 <hex>
//! ```

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use clap::Parser;
use keystead_chat_sync::rooms::Rooms;
use keystead_chat_sync::tcp::{AddressPolicy, TcpConnector};
use keystead_common::Decode;
use keystead_wire::room::{self, filed_in, Network, RoomMessage};

#[derive(Parser)]
#[command(
    name = "kstd-channel-publish",
    about = "Post a signed Keystead team message to chat relays"
)]
struct Cli {
    /// The network the message was signed for: regtest, testnet or mainnet.
    #[arg(long)]
    network: String,
    /// A relay to post to, as host:port. Repeat for each relay.
    #[arg(long = "relay", required = true)]
    relays: Vec<String>,
    /// The signed message in hex, as `kstd-keytool team-sign` printed it.
    message: String,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let network = Network::from_name(&cli.network)
        .with_context(|| format!("unknown network `{}`", cli.network))?;
    let bytes = hex::decode(cli.message.trim()).context("the message isn't hex")?;
    let message =
        RoomMessage::from_bytes(&bytes).map_err(|e| anyhow!("that isn't a room message: {e}"))?;
    if message.draft.network != network {
        bail!(
            "the message was signed for {}, not {}",
            message.draft.network.name(),
            network.name()
        );
    }
    if !message.by_team() {
        bail!(
            "the message isn't signed by a team key {} trusts, so no wallet would show it",
            network.name()
        );
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("this computer's clock is before 1970")?
        .as_secs();
    let filed = filed_in(&message.draft, true);
    room::check(&bytes, network, filed, now, None)
        .map_err(|e| anyhow!("the message doesn't check: {e}"))?;

    let connector = || TcpConnector::new(network.params().magic, AddressPolicy::Any);
    let mut rooms = Rooms::new(connector(), network);
    let report = rooms.publish(&cli.relays, &message, now);
    for problem in &report.problems {
        eprintln!("{problem}");
    }
    let mut confirmed = 0;
    for relay in &report.held_by {
        let mut reader = Rooms::new(connector(), network);
        let read = reader.read(std::slice::from_ref(relay), now);
        if reader.board().holds(&message) {
            println!("{relay}: holds it");
            confirmed += 1;
        } else if read.read_from == 0 {
            println!("{relay}: took it, but couldn't be read back");
        } else {
            println!("{relay}: took it but doesn't serve it (it needs the relay with rooms)");
        }
    }
    println!("message {}", hex::encode(message.id()));
    if confirmed == 0 {
        bail!("no relay serves it yet");
    }
    println!("served by {confirmed} of {} relays", cli.relays.len());
    Ok(())
}
