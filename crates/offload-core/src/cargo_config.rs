//! The settings of Cargo configuration files that the host needs (D-066).

use std::{collections::BTreeMap, path::Path};

use toml::{Table, Value};

/// One configuration file of the client.
#[derive(Clone, Copy, Debug)]
pub struct ConfigFile<'a> {
    /// The folder that holds `.cargo`, against which Cargo resolves relative
    /// paths.
    pub dir: &'a Path,
    /// Whether the host has the file, as part of the worktree.
    pub in_worktree: bool,
    pub text: &'a str,
}

/// What [`config_settings`] takes from the files.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ConfigSettings {
    /// Cargo variables, in order of their names.
    pub vars: Vec<(String, String)>,
    /// Settings that the host does not get. No line holds a value.
    pub warnings: Vec<String>,
}

/// The variables that give remote Cargo the settings of `files` that change
/// fingerprints. `files` are in Cargo's order, highest precedence first.
///
/// It reads only `build.incremental`, `build.rustflags`, the `linker` and
/// `rustflags` of a `target.<triple>`, and `profile.*`. No other table is
/// read, so no `[env]` value and no token leaves the client.
pub fn config_settings(files: &[ConfigFile<'_>]) -> ConfigSettings {
    let mut found = Found::default();
    for file in files {
        match toml::from_str::<Table>(file.text) {
            Ok(table) => found.read(file, &table),
            // The error of the parser would quote the line.
            Err(_) => found.warn(file, "the file, which is not valid TOML,"),
        }
    }
    found.finish()
}

#[derive(Default)]
struct Found {
    /// The winner of each scalar variable; `None` when a file of the
    /// worktree wins.
    scalars: BTreeMap<String, Option<String>>,
    lists: BTreeMap<String, List>,
    warnings: Vec<String>,
}

#[derive(Default)]
struct List {
    /// The words of each outer file, highest precedence first.
    outer: Vec<Vec<String>>,
    /// The list cannot go into a variable.
    skip: bool,
}

impl Found {
    fn read(&mut self, file: &ConfigFile<'_>, table: &Table) {
        if let Some(build) = table.get("build").and_then(Value::as_table) {
            if let Some(value) = build.get("incremental") {
                self.scalar(file, "CARGO_BUILD_INCREMENTAL", text(value));
            }
            if let Some(value) = build.get("rustflags") {
                self.list(file, "CARGO_BUILD_RUSTFLAGS", value);
            }
        }
        for (triple, target) in entries(table, "target") {
            let Some(target) = target.as_table() else {
                continue;
            };
            let linker = target.get("linker");
            let rustflags = target.get("rustflags");
            if linker.is_none() && rustflags.is_none() {
                continue;
            }
            if triple.starts_with("cfg(") {
                if !file.in_worktree {
                    self.warn(
                        file,
                        "the linker and rustflags of a `target.'cfg(...)'` table",
                    );
                }
                continue;
            }
            let Some(triple) = variable_part(triple) else {
                self.warn(file, "a target table with an unusual name");
                continue;
            };
            if let Some(value) = linker {
                let linker = value.as_str().map(|linker| {
                    if linker.contains('/') && !linker.starts_with('/') {
                        file.dir.join(linker).to_string_lossy().into_owned()
                    } else {
                        linker.to_owned()
                    }
                });
                self.scalar(file, &format!("CARGO_TARGET_{triple}_LINKER"), linker);
            }
            if let Some(value) = rustflags {
                self.list(file, &format!("CARGO_TARGET_{triple}_RUSTFLAGS"), value);
            }
        }
        for (profile, settings) in entries(table, "profile") {
            let (Some(profile), Some(settings)) = (variable_part(profile), settings.as_table())
            else {
                self.warn(file, "a profile with an unusual name");
                continue;
            };
            self.profile(file, &format!("CARGO_PROFILE_{profile}"), settings);
        }
    }

    /// The keys of one profile, or of its `build-override` table.
    fn profile(&mut self, file: &ConfigFile<'_>, prefix: &str, settings: &Table) {
        for (key, value) in settings {
            match (value, variable_part(key)) {
                (Value::Table(inner), _) if key == "build-override" => {
                    self.profile(file, &format!("{prefix}_BUILD_OVERRIDE"), inner);
                }
                (Value::String(_) | Value::Integer(_) | Value::Boolean(_), Some(key)) => {
                    self.scalar(file, &format!("{prefix}_{key}"), text(value));
                }
                _ if file.in_worktree => {}
                _ => self.warn(
                    file,
                    "a profile setting without a variable, such as a `package` table",
                ),
            }
        }
    }

    fn scalar(&mut self, file: &ConfigFile<'_>, variable: &str, value: Option<String>) {
        let Some(value) = value else {
            return;
        };
        self.scalars
            .entry(variable.to_owned())
            .or_insert_with(|| (!file.in_worktree).then_some(value));
    }

    fn list(&mut self, file: &ConfigFile<'_>, variable: &str, value: &Value) {
        let words: Vec<String> = match value {
            Value::String(line) => line.split_whitespace().map(str::to_owned).collect(),
            Value::Array(words) => words
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            _ => return,
        };
        let list = self.lists.entry(variable.to_owned()).or_default();
        if file.in_worktree {
            // A string of the file replaces the other values, it joins none.
            list.skip |= value.is_str();
            return;
        }
        // A variable is split at spaces.
        if words
            .iter()
            .any(|word| word.chars().any(|c| c.is_whitespace() || c.is_control()))
        {
            list.skip = true;
            self.warn(file, "rustflags with a space inside one flag");
        } else {
            list.outer.push(words);
        }
    }

    fn warn(&mut self, file: &ConfigFile<'_>, what: &str) {
        self.warnings.push(format!(
            "{what} in the Cargo configuration of {} does not reach the remote host",
            file.dir.display()
        ));
    }

    fn finish(self) -> ConfigSettings {
        let mut vars: BTreeMap<String, String> = self
            .scalars
            .into_iter()
            .filter_map(|(name, value)| Some((name, value?)))
            .collect();
        for (name, list) in self.lists {
            let words: Vec<String> = list.outer.into_iter().rev().flatten().collect();
            if !list.skip && !words.is_empty() {
                vars.insert(name, words.join(" "));
            }
        }
        ConfigSettings {
            vars: vars.into_iter().collect(),
            warnings: self.warnings,
        }
    }
}

fn entries<'a>(table: &'a Table, key: &str) -> impl Iterator<Item = (&'a String, &'a Value)> {
    table
        .get(key)
        .and_then(Value::as_table)
        .into_iter()
        .flatten()
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Integer(number) => Some(number.to_string()),
        Value::Boolean(flag) => Some(flag.to_string()),
        _ => None,
    }
}

/// `name` as part of a Cargo variable name, or `None` when it has characters
/// that a variable name cannot hold.
fn variable_part(name: &str) -> Option<String> {
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .then(|| name.to_ascii_uppercase().replace(['-', '.'], "_"))
}

/// Whether the configuration file `text` names a runner for a target or a
/// build target, which decide how `cargo run` starts a program. A file that
/// is not TOML names none; Cargo reports it.
///
/// ```
/// use offload_core::config_runs_elsewhere;
///
/// assert!(config_runs_elsewhere("[target.'cfg(unix)']\nrunner = \"sudo\""));
/// assert!(config_runs_elsewhere("[build]\ntarget = \"wasm32-wasip1\""));
/// assert!(!config_runs_elsewhere("[target.x86_64-unknown-linux-gnu]\nlinker = \"clang\""));
/// ```
#[must_use]
pub fn config_runs_elsewhere(text: &str) -> bool {
    let Ok(table) = text.parse::<toml::Table>() else {
        return false;
    };
    let runner = table
        .get("target")
        .and_then(toml::Value::as_table)
        .is_some_and(|targets| {
            targets
                .values()
                .any(|target| target.get("runner").is_some())
        });
    runner
        || table
            .get("build")
            .is_some_and(|build| build.get("target").is_some())
}

#[cfg(test)]
#[path = "cargo_config_tests.rs"]
mod tests;
