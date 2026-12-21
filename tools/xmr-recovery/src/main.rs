//! `kstd-xmr-recover`: a Keystead wallet's XMR without Keystead (ADR 0059,
//! "Recovery tool"). The words are typed with echo off, never taken from
//! the command line (so they don't reach shell history), and nothing is
//! written to disk: it shows anything secret only on a terminal, never into
//! a file or a pipe. No network code at all.
//!
//! Usage: `kstd-xmr-recover [--stagenet] [--show-keys]`, or
//! `kstd-xmr-recover --open FILE` for a Keystead XMR export file.

use std::io::{IsTerminal as _, Read as _, Write as _};
use std::process::ExitCode;

use keystead_xmr::export::{self, MAX_FILE_BYTES};
use keystead_xmr::MoneroNetwork;
use kstd_xmr_recover::recover;
use zeroize::Zeroizing;

const USAGE: &str = "usage: kstd-xmr-recover [--stagenet] [--show-keys]
       kstd-xmr-recover --open FILE

Type your Keystead recovery phrase (12 or 24 words) when asked. It isn't
shown as you type. The tool prints the 25-word Monero seed and your Monero
address; with --show-keys, your private spend and view keys too.
--stagenet shows the address on Monero's test network (stagenet).
--open FILE shows what a Keystead XMR export file holds; it asks for the
password you chose when saving it.";

const ADVICE: &str =
    "In a Monero wallet (Monero GUI, Feather, Cake Wallet, Monerujo), choose to restore
from a 25-word seed and type these words. When it asks for a restore height, give
a date before your first XMR payment, or start from the beginning if unsure (slower).";

const WARNING: &str =
    "These words can spend all of this XMR. Don't photograph them or store them online.
Your recovery phrase also covers every other coin in the wallet: keep it safe too.";

enum Mode {
    Phrase {
        network: MoneroNetwork,
        show_keys: bool,
    },
    Open(std::path::PathBuf),
}

fn parse_args() -> Result<Option<Mode>, ()> {
    let mut network = MoneroNetwork::Mainnet;
    let mut show_keys = false;
    let mut open = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--stagenet") => network = MoneroNetwork::Stagenet,
            Some("--show-keys") => show_keys = true,
            Some("--open") => open = Some(args.next().ok_or(())?.into()),
            Some("-h" | "--help") => return Ok(None),
            _ => return Err(()),
        }
    }
    Ok(Some(match open {
        Some(path) => Mode::Open(path),
        None => Mode::Phrase { network, show_keys },
    }))
}

fn main() -> ExitCode {
    let mode = match parse_args() {
        Ok(Some(mode)) => mode,
        Ok(None) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(()) => {
            // Never echo what was given: it may be the phrase itself.
            eprintln!(
                "That option isn't known. Don't type your words on the command line: the \
                 tool asks for them.\n\n{USAGE}"
            );
            return ExitCode::from(2);
        }
    };
    // Shown only on a screen: never into a file or a pipe, which would
    // write the words to disk (review, L3).
    if !std::io::stdout().is_terminal() {
        eprintln!(
            "Run this in a terminal window, with its output on screen: it never writes the \
             words to a file."
        );
        return ExitCode::FAILURE;
    }
    println!("Keystead XMR recovery. Use a computer you trust, ideally offline.");
    println!("Nothing you type is saved, and this tool never connects to the internet.\n");
    match mode {
        Mode::Phrase { network, show_keys } => from_phrase(network, show_keys),
        Mode::Open(path) => from_file(&path),
    }
}

fn hidden(prompt: &str) -> Option<Zeroizing<String>> {
    match rpassword::prompt_password(prompt) {
        Ok(text) => Some(Zeroizing::new(text)),
        Err(_) => {
            eprintln!("Couldn't read from the terminal. Run it in a terminal window.");
            None
        }
    }
}

fn from_phrase(network: MoneroNetwork, show_keys: bool) -> ExitCode {
    let Some(phrase) = hidden("Your recovery phrase (hidden as you type): ") else {
        return ExitCode::FAILURE;
    };
    let recovered = match recover(&phrase, network) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("\n{e}.");
            return ExitCode::FAILURE;
        }
    };
    drop(phrase);
    let mut out = std::io::stdout().lock();
    let _ = writeln!(
        out,
        "\nYour Monero main address:\n  {}\n\n(Keystead gives a new address each time you \
         receive; payments to all of them belong to these words, and a Monero wallet restored \
         from them finds every one.)\n",
        recovered.address
    );
    let _ = writeln!(
        out,
        "Your 25-word Monero seed (any Monero wallet restores from it):\n  {}\n",
        recovered.words.as_str()
    );
    if show_keys {
        let _ = writeln!(out, "Private spend key: {}", recovered.spend_key.as_str());
        let _ = writeln!(out, "Private view key:  {}\n", recovered.view_key.as_str());
    }
    let _ = writeln!(out, "{ADVICE}\n\n{WARNING}");
    ExitCode::SUCCESS
}

fn from_file(path: &std::path::Path) -> ExitCode {
    let mut bytes = Vec::new();
    let read = std::fs::File::open(path).and_then(|f| {
        f.take(u64::try_from(MAX_FILE_BYTES).unwrap_or(u64::MAX))
            .read_to_end(&mut bytes)
    });
    if read.is_err() {
        eprintln!("Couldn't read that file.");
        return ExitCode::FAILURE;
    }
    let Some(password) = hidden("The file's password (hidden as you type): ") else {
        return ExitCode::FAILURE;
    };
    let contents = match export::open(&bytes, &password) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("\n{e}.");
            return ExitCode::FAILURE;
        }
    };
    drop(password);
    let mut out = std::io::stdout().lock();
    let _ = writeln!(
        out,
        "\nNetwork: {}\nMain address:\n  {}\nRestore height: {}\nPrivate view key: {}",
        contents.network, contents.address, contents.restore_height, contents.view_key
    );
    match (&contents.words, &contents.spend_key) {
        (Some(words), Some(spend)) => {
            let _ = writeln!(
                out,
                "Private spend key: {spend}\n\n25-word Monero seed:\n  {words}\n\n{ADVICE}\n\n\
                 {WARNING}"
            );
        }
        _ => {
            let _ = writeln!(
                out,
                "\nThis is a view-only export: a Monero wallet set up from the address and view \
                 key can see this XMR but not spend it."
            );
        }
    }
    ExitCode::SUCCESS
}
