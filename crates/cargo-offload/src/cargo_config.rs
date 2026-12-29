//! The Cargo configuration files of this machine, and the linkers that they
//! name (D-066).

use std::{
    fs,
    path::{Path, PathBuf},
};

use offload_core::{ConfigFile, ConfigSettings, config_runs_elsewhere, config_settings};

/// The settings that the host needs from the configuration files that Cargo
/// reads in `current_dir`: those of each folder above it, then the one of
/// `cargo_home`. A file that does not exist or cannot be read is left out,
/// as local Cargo reports it.
pub fn discover(current_dir: &Path, cargo_home: &Path, worktree: &Path) -> ConfigSettings {
    let files = read_files(current_dir, cargo_home);
    let files: Vec<ConfigFile<'_>> = files
        .iter()
        .map(|(path, text)| ConfigFile {
            // The folder of `.cargo`.
            dir: path.ancestors().nth(2).unwrap_or(path),
            in_worktree: path.starts_with(worktree),
            text,
        })
        .collect();
    config_settings(&files)
}

/// Whether a configuration file that Cargo reads in `current_dir` names a
/// runner or a build target, so `cargo run` starts a program in a way of
/// its own (D-070).
pub fn runs_elsewhere(current_dir: &Path, cargo_home: &Path) -> bool {
    read_files(current_dir, cargo_home)
        .iter()
        .any(|(_, text)| config_runs_elsewhere(text))
}

/// The configuration files that Cargo reads in `current_dir`, with their
/// text.
fn read_files(current_dir: &Path, cargo_home: &Path) -> Vec<(PathBuf, String)> {
    let mut folders: Vec<PathBuf> = current_dir
        .ancestors()
        .map(|folder| folder.join(".cargo"))
        .collect();
    if !folders.iter().any(|folder| folder == cargo_home) {
        folders.push(cargo_home.to_path_buf());
    }
    folders
        .into_iter()
        .filter_map(|folder| {
            // Cargo takes `config` when both exist.
            ["config", "config.toml"].into_iter().find_map(|name| {
                let path = folder.join(name);
                let text = fs::read_to_string(&path).ok()?;
                Some((path, text))
            })
        })
        .collect()
}

/// `vars` without the linkers that the host does not have, and one warning
/// for each of those.
///
/// `has` answers whether the host has an executable at an absolute path, or
/// `None` when it cannot be asked. `provide` puts a path of the Nix store
/// there. A linker name without a path is left to the `PATH` of the host.
pub fn available_linkers(
    vars: Vec<(String, String)>,
    has: impl Fn(&str) -> Option<bool>,
    provide: impl Fn(&str) -> Result<(), String>,
) -> (Vec<(String, String)>, Vec<String>) {
    let mut warnings = Vec::new();
    let vars = vars
        .into_iter()
        .filter(|(name, path)| {
            if !name.ends_with("_LINKER") || !path.starts_with('/') || has(path) != Some(false) {
                return true;
            }
            let failure = if path.starts_with("/nix/store/") {
                match provide(path) {
                    Ok(()) if has(path) != Some(false) => return true,
                    Ok(()) => String::new(),
                    Err(error) => format!(": {error}"),
                }
            } else {
                String::new()
            };
            warnings.push(format!(
                "the host has no linker {path}, so it uses its own, and local Cargo builds \
                 again after the sync{failure}"
            ));
            false
        })
        .collect();
    (vars, warnings)
}

#[cfg(test)]
#[path = "cargo_config_tests.rs"]
mod tests;
