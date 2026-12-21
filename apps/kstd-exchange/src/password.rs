//! Reading the keystore password: typed with the console's echo off, or
//! from a file for unattended restarts (`--password-file`, refused unless
//! only this account can open it). Never from an argument or the
//! environment, where other processes and logs can see it.

use std::io::{self, BufRead, Write};
use std::path::Path;

use anyhow::{bail, Context, Result};
use keystead_wallet_core::private_file::is_private;
use zeroize::Zeroizing;

/// The longest password file read.
const MAX_FILE: u64 = 1024;

/// The password from `path`: its first line, which must be the whole file.
pub fn from_file(path: &Path) -> Result<Zeroizing<String>> {
    if !is_private(path).with_context(|| format!("checking {}", path.display()))? {
        bail!(
            "{} can be read by other accounts on this computer; make it this account's only ({})",
            path.display(),
            if cfg!(windows) {
                format!(
                    "icacls \"{}\" /inheritance:r /grant:r \"%USERNAME%:F\"",
                    path.display()
                )
            } else {
                format!("chmod 600 '{}'", path.display())
            }
        );
    }
    let meta = std::fs::metadata(path)?;
    if meta.len() > MAX_FILE {
        bail!("{} is too large to be a password file", path.display());
    }
    let text = Zeroizing::new(
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?,
    );
    let line = text.strip_suffix('\n').unwrap_or(&text);
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.contains('\n') {
        bail!(
            "{} must hold the password alone, on one line",
            path.display()
        );
    }
    Ok(Zeroizing::new(line.to_string()))
}

/// Asks for a secret on the console, without echoing what is typed.
pub fn prompt(label: &str) -> Result<Zeroizing<String>> {
    eprint!("{label}: ");
    io::stderr().flush()?;
    let guard = EchoOff::new();
    let mut line = Zeroizing::new(String::new());
    let read = io::stdin().lock().read_line(&mut line);
    drop(guard);
    eprintln!();
    read?;
    while line.ends_with('\n') || line.ends_with('\r') {
        line.pop();
    }
    Ok(line)
}

/// Turns the console's echo off while it lives; restores it when dropped.
struct EchoOff {
    #[cfg(windows)]
    restore: Option<(windows_sys::Win32::Foundation::HANDLE, u32)>,
    #[cfg(unix)]
    restore: bool,
}

impl EchoOff {
    #[cfg(windows)]
    fn new() -> Self {
        use windows_sys::Win32::System::Console::{
            GetConsoleMode, GetStdHandle, SetConsoleMode, ENABLE_ECHO_INPUT, STD_INPUT_HANDLE,
        };
        // SAFETY: plain Win32 console calls on this process's own input
        // handle; `mode` is a local the call writes.
        unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE);
            let mut mode = 0u32;
            if GetConsoleMode(handle, &mut mode) == 0 {
                // Not a console (piped input): nothing is echoed anyway.
                return EchoOff { restore: None };
            }
            SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT);
            EchoOff {
                restore: Some((handle, mode)),
            }
        }
    }

    #[cfg(unix)]
    fn new() -> Self {
        // `stty` on the controlling terminal; without one (piped input)
        // there is nothing to echo.
        let off = std::process::Command::new("stty")
            .arg("-echo")
            .stdin(std::process::Stdio::inherit())
            .status()
            .is_ok_and(|s| s.success());
        EchoOff { restore: off }
    }

    #[cfg(not(any(windows, unix)))]
    fn new() -> Self {
        EchoOff {}
    }
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some((handle, mode)) = self.restore {
            // SAFETY: restores the mode read from this same handle above.
            unsafe {
                windows_sys::Win32::System::Console::SetConsoleMode(handle, mode);
            }
        }
        #[cfg(unix)]
        if self.restore {
            let _ = std::process::Command::new("stty")
                .arg("echo")
                .stdin(std::process::Stdio::inherit())
                .status();
        }
    }
}
