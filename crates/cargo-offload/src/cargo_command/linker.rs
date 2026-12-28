//! A linker of the Nix store that the configuration of this machine names
//! (D-066). The host gets the derivation and realises it, as for the dev
//! shell.

use offload_core::{ShellWord, StoreDerivation};

use crate::{nix::NixCli, ssh_session::SshSession};

/// The remote folder of the roots that keep the linkers from the garbage
/// collector, relative to the remote home.
const ROOTS: &str = ".cache/cargo-offload/linkers";

/// Whether the host has an executable at `path`; `None` when `ssh` cannot
/// ask.
pub(super) fn host_has(session: &SshSession, path: &str) -> Option<bool> {
    let path = ShellWord::quote(path).ok()?;
    let status = session
        .remote_command(&format!("test -x {}", path.as_str()))
        .status()
        .ok()?;
    match status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// Builds or fetches the store path of `linker` on the host.
pub(super) fn provide(session: &SshSession, nix: &NixCli, linker: &str) -> Result<(), String> {
    // `/nix/store/<name>` holds the linker.
    let root: String = linker.split('/').take(4).collect::<Vec<_>>().join("/");
    let name = root.rsplit('/').next().unwrap_or_default();
    let drv: StoreDerivation = nix
        .derivation_of(&root)
        .map_err(|error| error.to_string())?;
    nix.copy_derivation(session.options(), session.host(), &drv)
        .map_err(|error| error.to_string())?;
    let quoted = |text: &str| ShellWord::quote(text).map_err(|error| error.to_string());
    let line = format!(
        "nix-store --realise {} --add-root {}",
        quoted(drv.as_str())?.as_str(),
        quoted(&format!("{ROOTS}/{name}"))?.as_str()
    );
    let status = session
        .remote_command(&line)
        .stdout(std::process::Stdio::null())
        .status()
        .map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "`nix-store --realise` failed on the host ({status})"
        ))
    }
}
