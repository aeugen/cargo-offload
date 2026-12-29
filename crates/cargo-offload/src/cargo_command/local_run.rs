//! `cargo offload run [args] [-- program args]`: build on the remote host,
//! then run locally (D-007). The host records the program that its `cargo
//! run` selects, and the client fetches that program and starts it (D-070).
//! With `--sync-target`, or when local settings change how a program starts,
//! the whole target syncs instead and the local `cargo run` starts it.
//! Before the program starts, the client checks that it can start on this
//! machine (D-054).

use std::{
    error::Error,
    ffi::{OsStr, OsString},
    fmt::{self, Display, Formatter},
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use offload_core::{ElfLayout, FileRange, RunInfo, interpreter_path, is_stub_loader, run_program};

use crate::cargo_config;

/// Variables that the remote shell and tools set for themselves, which the
/// program does not get.
const HOST_VARIABLES: [&str; 10] = [
    "PATH",
    "PWD",
    "OLDPWD",
    "SHLVL",
    "_",
    "HOME",
    "CARGO_HOME",
    "MAKEFLAGS",
    // A wrapped Cargo of the host names its certificate store.
    "SSL_CERT_DIR",
    "SSL_CERT_FILE",
];

/// The variable that lists the folders of dynamic libraries.
const LIBRARY_PATH: &str = "LD_LIBRARY_PATH";

/// Whether the environment variable `name` changes how `cargo run` starts a
/// program: a runner, or a build for a named target.
pub fn names_another_way_to_run(name: &str) -> bool {
    name == "CARGO_BUILD_TARGET" || (name.starts_with("CARGO_TARGET_") && name.ends_with("_RUNNER"))
}

/// The program that `run` starts on this machine after the call.
#[derive(Debug)]
pub enum Launch {
    /// The local `cargo run`, after a full sync.
    Cargo(LocalRun),
    /// The program that came back from the host.
    Program {
        command: Box<Command>,
        program: PathBuf,
        /// The line that says what starts, unless the call asked for quiet.
        running: Option<String>,
    },
}

impl Launch {
    /// The command that starts the program, after the check that its loader
    /// is here (D-054).
    pub fn command(self) -> Result<Command, MissingInterpreter> {
        match self {
            Self::Cargo(run) => {
                check_interpreter(run.program_query())?;
                Ok(run.command())
            }
            Self::Program {
                command,
                program,
                running,
            } => {
                check_program(program)?;
                if let Some(line) = running {
                    eprintln!("{line}");
                }
                Ok(*command)
            }
        }
    }
}

/// The arguments of `cargo offload run`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalRun {
    /// The Cargo arguments, before the first `--`.
    cargo_args: Vec<OsString>,
    /// The arguments of the program, after the first `--`. `None` without
    /// a `--`.
    program_args: Option<Vec<OsString>>,
}

impl LocalRun {
    /// Splits `args` (`run` or its alias `r`, then its arguments) at the
    /// first `--`. `None` for any other subcommand.
    pub fn split(args: &[OsString]) -> Option<Self> {
        let (subcommand, rest) = args.split_first()?;
        if subcommand != "run" && subcommand != "r" {
            return None;
        }
        Some(match rest.iter().position(|arg| arg == "--") {
            Some(dash) => Self {
                cargo_args: rest[..dash].to_vec(),
                program_args: Some(rest[dash + 1..].to_vec()),
            },
            None => Self {
                cargo_args: rest.to_vec(),
                program_args: None,
            },
        })
    }

    /// The remote command: `build` with the Cargo arguments.
    pub fn remote_args(&self) -> Vec<OsString> {
        let mut args = Vec::with_capacity(self.cargo_args.len() + 1);
        args.push(OsString::from("build"));
        args.extend(self.cargo_args.iter().cloned());
        args
    }

    /// The remote command that selects and records the program: `run` with
    /// the Cargo arguments. The program arguments stay on this machine.
    pub fn fetch_args(&self) -> Vec<OsString> {
        let mut args = Vec::with_capacity(self.cargo_args.len() + 1);
        args.push(OsString::from("run"));
        args.extend(self.cargo_args.iter().cloned());
        args
    }

    /// Whether the call asks for Cargo's help, which starts no program.
    pub fn asks_help(&self) -> bool {
        self.cargo_args
            .iter()
            .any(|arg| arg == "-h" || arg == "--help")
    }

    /// Whether only the local Cargo knows how to start the program: the
    /// call names a target or a runner, or a Cargo configuration file does.
    pub fn needs_local_cargo(&self, current_dir: &Path, cargo_home: &Path) -> bool {
        let named = self.cargo_args.iter().any(|arg| {
            let arg = arg.to_string_lossy();
            arg == "--target"
                || arg.starts_with("--target=")
                || arg.contains("runner")
                || arg.contains("build.target=")
        });
        named || cargo_config::runs_elsewhere(current_dir, cargo_home)
    }

    /// The start of the program that came back into the target folder
    /// `target` of `worktree`, as `cargo run` in `current_dir` would start
    /// it: the arguments that Cargo gave it and those after `--`, and the
    /// variables that Cargo set, with the paths of this worktree.
    pub fn program(
        &self,
        info: &RunInfo,
        target: &Path,
        worktree: &Path,
        current_dir: &Path,
        cargo: &OsStr,
    ) -> Launch {
        let program = target.join(&info.program);
        let local = |value: &[u8]| replace_tree(value, &info.tree, worktree);
        let mut command = Command::new(&program);
        // Cargo names the program as it lies from the current folder.
        let shown = match program.strip_prefix(current_dir) {
            Ok(path) if path.components().count() == 1 => Path::new(".").join(path),
            Ok(path) => path.to_path_buf(),
            Err(_) => program.clone(),
        };
        command.arg0(&shown).current_dir(current_dir);
        let args: Vec<OsString> = info
            .args
            .iter()
            .map(|arg| OsString::from_vec(arg.clone()))
            .chain(self.program_args.iter().flatten().cloned())
            .collect();
        command.args(&args);
        for (name, value) in &info.env {
            let name = OsStr::from_bytes(name);
            let host = name.to_str().is_some_and(|name| {
                HOST_VARIABLES.contains(&name)
                    || names_another_way_to_run(name)
                    || name == LIBRARY_PATH
                    || name.starts_with("RUSTUP_")
                    || name.starts_with("MBX_")
            });
            if host {
                continue;
            }
            if name == "CARGO" {
                command.env(name, cargo);
            } else {
                command.env(name, local(value));
            }
        }
        // The folders that Cargo added go before those of this shell.
        let library_path = info
            .env
            .iter()
            .find(|(name, _)| name == LIBRARY_PATH.as_bytes());
        if let Some((_, value)) = library_path {
            let before: Vec<&[u8]> = info.library_path_before.split(|&b| b == b':').collect();
            let mut folders: Vec<Vec<u8>> = value
                .split(|&b| b == b':')
                .filter(|folder| !before.contains(folder))
                .map(|folder| local(folder).into_vec())
                .collect();
            if let Some(here) = std::env::var_os(LIBRARY_PATH).filter(|value| !value.is_empty()) {
                folders.push(here.into_vec());
            }
            command.env(LIBRARY_PATH, OsString::from_vec(folders.join(&b':')));
        }
        let quiet = self
            .cargo_args
            .iter()
            .any(|arg| arg == "-q" || arg == "--quiet");
        let running = (!quiet).then(|| {
            let mut words = vec![shown.display().to_string()];
            words.extend(args.iter().map(|arg| arg.to_string_lossy().into_owned()));
            format!("     Running `{}`", words.join(" "))
        });
        Launch::Program {
            command: Box::new(command),
            program,
            running,
        }
    }

    /// The local command: `cargo run` with the Cargo arguments, then `--`
    /// and the program arguments when the call had a `--`. `cargo` comes
    /// from `PATH`, so a dev shell with mbx runs it through mbx, as the
    /// local target expects.
    pub fn command(&self) -> Command {
        let mut command = Command::new("cargo");
        command.arg("run").args(&self.cargo_args);
        if let Some(program_args) = &self.program_args {
            command.arg("--").args(program_args);
        }
        command
    }

    /// `cargo build --message-format=json` with the Cargo arguments: the
    /// build that `cargo run` does first. After the sync it finds every
    /// unit fresh, and its messages name the program that `cargo run`
    /// starts.
    pub fn program_query(&self) -> Command {
        let mut command = Command::new("cargo");
        command
            .arg("build")
            .arg("--message-format=json")
            .args(&self.cargo_args);
        command
    }
}

/// Checks that the program which the JSON messages of `query` name can
/// start on this machine: that its ELF interpreter is a working loader
/// here (D-054). A program of a host without Nix, for example, needs
/// `/lib64/ld-linux-x86-64.so.2`, which a NixOS client lacks or provides
/// only as the stub of [`is_stub_loader`].
///
/// The check passes when it cannot decide: `query` fails or names no
/// single program (see [`run_program`]), the program cannot be read, or it
/// is no ELF file. `cargo run` then reports its own error. A statically
/// linked program, which has no interpreter, passes. `query` runs without
/// output, so a local compile, which happens only when the sync left a
/// unit stale, shows its messages once, in `cargo run`.
pub fn check_interpreter(mut query: Command) -> Result<(), MissingInterpreter> {
    let output = query.stdin(Stdio::null()).stderr(Stdio::null()).output();
    let Some(program) = output
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| run_program(&output.stdout))
    else {
        return Ok(());
    };
    check_program(PathBuf::from(program))
}

/// The check of [`check_interpreter`] for the program at `program`.
fn check_program(program: PathBuf) -> Result<(), MissingInterpreter> {
    match interpreter_of(&program) {
        Ok(Some(interpreter)) if !provides_loader(&interpreter) => Err(MissingInterpreter {
            program,
            interpreter,
        }),
        Ok(_) | Err(_) => Ok(()),
    }
}

/// `value` with the worktree `tree` of the host replaced by `worktree`,
/// where it stands for itself or starts a path.
fn replace_tree(value: &[u8], tree: &Path, worktree: &Path) -> OsString {
    let tree = tree.as_os_str().as_bytes();
    let worktree = worktree.as_os_str().as_bytes();
    if tree.is_empty() || tree == worktree {
        return OsString::from_vec(value.to_vec());
    }
    let mut replaced = Vec::with_capacity(value.len());
    let mut at = 0;
    while at < value.len() {
        let rest = &value[at..];
        let ends = rest
            .get(tree.len())
            .is_none_or(|&next| matches!(next, b'/' | b':'));
        if rest.starts_with(tree) && ends {
            replaced.extend_from_slice(worktree);
            at += tree.len();
        } else {
            replaced.push(value[at]);
            at += 1;
        }
    }
    OsString::from_vec(replaced)
}

/// Whether this machine provides `interpreter` as a working loader: the
/// path resolves through its links, and not to the stub loader of NixOS. A
/// loader of `programs.nix-ld` passes.
pub fn provides_loader(interpreter: &Path) -> bool {
    fs::canonicalize(interpreter).is_ok_and(|resolved| !is_stub_loader(&resolved))
}

/// The ELF interpreter of `program`, or `None` for a file that is no ELF
/// file or has no interpreter. Reads the ELF header, the program headers,
/// and the interpreter path, not the whole file.
fn interpreter_of(program: &Path) -> io::Result<Option<PathBuf>> {
    let mut file = File::open(program)?;
    let header = read_range(
        &mut file,
        FileRange {
            offset: 0,
            len: ElfLayout::HEADER_LEN,
        },
    )?;
    let Some(layout) = ElfLayout::parse(&header) else {
        return Ok(None);
    };
    let headers = read_range(&mut file, layout.program_headers())?;
    let Some(segment) = layout.interpreter(&headers) else {
        return Ok(None);
    };
    let path = read_range(&mut file, segment)?;
    Ok(Some(PathBuf::from(OsStr::from_bytes(interpreter_path(
        &path,
    )))))
}

/// At most `range.len` bytes from `range.offset`; fewer at the end of the
/// file.
fn read_range(file: &mut File, range: FileRange) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(range.offset))?;
    let mut bytes = Vec::with_capacity(range.len);
    file.by_ref()
        .take(u64::try_from(range.len).unwrap_or(u64::MAX))
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// A program of `cargo offload run` whose ELF interpreter this machine
/// does not have (D-054).
#[derive(Debug, PartialEq, Eq)]
pub struct MissingInterpreter {
    pub program: PathBuf,
    pub interpreter: PathBuf,
}

impl Display for MissingInterpreter {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the program {} needs the loader {}, which this machine does not provide (it is \
             missing, or only the stub of NixOS), so `cargo run` cannot start it; on NixOS, \
             enable programs.nix-ld, or give the project a flake so the remote host builds \
             in Nix mode",
            self.program.display(),
            self.interpreter.display()
        )
    }
}

impl Error for MissingInterpreter {}

#[cfg(test)]
#[path = "local_run_tests.rs"]
mod tests;
