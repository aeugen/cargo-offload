//! What a call brings back besides the units (D-070): the programs that a
//! user runs or links against, without their debug information, or the one
//! program of `cargo offload run` with what starting it needs
//! (`docs/target-sync.md`, sections "Programs" and "Local run").

use std::path::PathBuf;

use crate::{ScriptCommand, ShellWord};

/// `command`, a `cargo run`, with the recorder as the runner of the host
/// target: Cargo builds, selects the program, and sets up its environment,
/// and the recorder writes both down in the workspace folder `workspace`
/// for the report of [`ReportListing::Run`], instead of starting it.
///
/// ```
/// use offload_core::{ScriptCommand, ShellWord, record_cargo_run};
///
/// let cargo = ScriptCommand::new(ShellWord::quote("cargo")?);
/// let recorded = record_cargo_run(ShellWord::home_path(".cache/ws")?, &cargo);
/// assert_ne!(recorded, cargo);
/// # Ok::<(), offload_core::QuoteError>(())
/// ```
#[must_use]
pub fn record_cargo_run(workspace: ShellWord, command: &ScriptCommand) -> ScriptCommand {
    let word = |text: &str| ShellWord::quote(text).expect("fixed text holds no NUL byte");
    ScriptCommand::new(word("sh"))
        .arg(word("-c"))
        .arg(word(&run_wrapper()))
        .arg(word("sh"))
        .arg(workspace)
        .args(command.words().iter().cloned())
}

/// What the target report of a call lists, which decides what the client
/// can copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReportListing {
    /// The units and the manifest of the full copy.
    #[default]
    Units,
    /// The target folder and its profile folders only: for a copy of `doc/`,
    /// and for a command that copies nothing.
    Folders,
    /// The programs of each profile folder, staged on the host. With
    /// `strip`, their copies have no debug information.
    Programs { strip: bool },
    /// The program that `cargo run` selected, with the libraries of the
    /// target that it links, staged on the host, and how to start it.
    Run { strip: bool },
}

/// How `cargo run` would have started the program.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunInfo {
    /// The program, relative to the target folder.
    pub program: String,
    /// The arguments that Cargo passed to it: those of the command before
    /// its `--`.
    pub args: Vec<Vec<u8>>,
    /// Each variable that Cargo added or changed, as `(name, value)`.
    pub env: Vec<(Vec<u8>, Vec<u8>)>,
    /// `LD_LIBRARY_PATH` before Cargo added its folders.
    pub library_path_before: Vec<u8>,
    /// The worktree as remote Cargo saw it, which the values of
    /// [`env`](Self::env) name.
    pub tree: PathBuf,
}

/// The name of the program that stands in for the runner of `cargo run` on
/// the host, as Cargo shows it in its `Running` line.
const RECORDER: &str = "cargo-offload-record-run";

/// A script for `sh -c <script> sh <ws> cargo run …`: it makes the recorder
/// the runner of the host target, so Cargo selects the program and sets up
/// its environment as always, and records both in `<ws>` instead of
/// starting it. Without a host triple it refuses, because the program would
/// then run on the host.
fn run_wrapper() -> String {
    format!(
        r##"ws=$(CDPATH= cd -- "$1" && pwd -P) || exit 101
shift
mkdir -p -- "$ws/run-bin" || exit 101
rm -f -- "$ws/run-env-before" "$ws/run-env-after" "$ws/run-argv" "$ws/run-path" "$ws/run-ldd"
cat >"$ws/run-bin/{RECORDER}" <<'END'
#!/bin/sh
umask 077
w=${{0%/run-bin/*}}
env -0 >"$w/run-env-after"
printf '%s\0' "$@" >"$w/run-argv"
case $1 in /*) p=$1 ;; *) p=$(pwd -P)/${{1#./}} ;; esac
printf '%s' "$p" >"$w/run-path"
ldd "$p" >"$w/run-ldd" 2>/dev/null || :
END
chmod 700 -- "$ws/run-bin/{RECORDER}" || exit 101
h=$(rustc -vV | sed -n 's/^host: //p' | tr 'a-z.-' 'A-Z__')
[ -n "$h" ] || {{ echo 'cargo-offload: rustc names no host target' >&2; exit 101; }}
export "CARGO_TARGET_${{h}}_RUNNER={RECORDER}"
PATH=$ws/run-bin:$PATH
export PATH
(umask 077; env -0 >"$ws/run-env-before")
exec "$@"
"##
    )
}

/// The shell functions that stage one file of the target `$t` in
/// `$ws/programs`, and print its `program` line. A copy is made again only
/// when the file or the choice to strip changed. A stripped copy keeps the
/// time of the file, so rsync skips an unchanged program.
const STAGE: &str = r#"stage() {
  s=$t/$1; d=$ws/programs/$1; k=$ws/program-keys/$1
  key="$(find -L "$s" -prune -printf '%i %s %T@ %C@') $strip"
  if [ ! -f "$d" ] || [ "$(cat -- "$k" 2>/dev/null)" != "$key" ]; then
    rm -f -- "$k" "$ws/program.tmp"
    mkdir -p -- "${d%/*}" "${k%/*}" && cp -p -- "$s" "$ws/program.tmp" || { printf 'stage-error %s\n' "$1"; return; }
    if [ "$strip" = yes ] && [ -x "$ws/program.tmp" ] && [ "$(head -c 4 -- "$ws/program.tmp" | od -An -c | tr -d ' ')" = 177ELF ]; then
      if ! strip --strip-debug "$ws/program.tmp" >/dev/null 2>&1; then
        printf 'strip-failed %s\n' "$1"
        cp -p -- "$s" "$ws/program.tmp" || { printf 'stage-error %s\n' "$1"; return; }
      fi
      touch -c -r "$s" -- "$ws/program.tmp"
    fi
    mv -f -- "$ws/program.tmp" "$d" && printf '%s\n' "$key" >"$k" || { printf 'stage-error %s\n' "$1"; return; }
  fi
  printf 'program %s\n' "$1"
}
"#;

/// The programs of the profile folder `$p`: the files of the folder that
/// are not hidden, and the uplifted examples, whose names end in no unit
/// hash. Debug information that lies beside a program stays on the host
/// when the programs are stripped.
const PROGRAMS_OF_PROFILE: &str = r#"    for s in "$t/$p"/* "$t/$p"/examples/*; do
      [ -f "$s" ] || continue
      r=${s#"$t"/}
      n=${s##*/}
      case $n in *[!A-Za-z0-9._+-]*) continue ;; esac
      case $r in "$p"/examples/*)
        h=${n%%.*}
        case $h in *-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]) continue ;; esac ;;
      esac
      case $strip$n in yes*.dwp) continue ;; esac
      stage "$r"
    done
"#;

/// Stages the program that the recorder wrote down and the libraries of the
/// target that it links, and prints how to start it. `hex` writes bytes
/// that a report line cannot carry.
const RUN_REPORT: &str = r#"hex() { od -An -v -tx1 | tr -d ' \n'; }
below_target() {
  case $1 in "$wt"/*) q=$rt/${1#"$wt"/} ;; *) q=$1 ;; esac
  qd=$(CDPATH= cd -- "${q%/*}" 2>/dev/null && pwd -P) || return 1
  tp=$(CDPATH= cd -- "$t" && pwd -P) || return 1
  case $qd/ in "$tp"/*) r=${qd#"$tp"/}/${q##*/} ;; *) return 1 ;; esac
}
if [ -n "$t" ] && [ -f "$ws/run-path" ] && below_target "$(cat -- "$ws/run-path")"; then
  printf 'run-program %s\n' "$r"
  stage "$r"
  sed -n 's/^.*=> \(\/.*\) (0x[0-9a-f]*)$/\1/p' "$ws/run-ldd" >"$ws/run-libs"
  while IFS= read -r l; do
    if below_target "$l"; then stage "$r"; fi
  done <"$ws/run-libs"
  printf 'run-tree %s\n' "$(printf %s "$wt" | hex)"
  xargs -0 -r sh -c 'shift; for a do printf "run-arg %s\n" "$(printf %s "$a" | od -An -v -tx1 | tr -d " \n")"; done' sh <"$ws/run-argv"
  LC_ALL=C sort -z "$ws/run-env-before" >"$ws/run-env-a"
  LC_ALL=C sort -z "$ws/run-env-after" >"$ws/run-env-b"
  LC_ALL=C comm -z -13 "$ws/run-env-a" "$ws/run-env-b" |
    xargs -0 -r sh -c 'for a do printf "run-env %s\n" "$(printf %s "$a" | od -An -v -tx1 | tr -d " \n")"; done' sh
  printf 'run-library-path %s\n' "$(sed -z -n 's/^LD_LIBRARY_PATH=//p' "$ws/run-env-before" | tr -d '\0' | hex)"
fi
rm -f -- "$ws/run-env-before" "$ws/run-env-after" "$ws/run-env-a" "$ws/run-env-b" "$ws/run-argv" "$ws/run-path" "$ws/run-ldd" "$ws/run-libs"
"#;

/// Pushes the listing of the profile folders of `$t` for `listing`, which
/// is not [`ReportListing::Units`], with the programs that it stages.
pub(crate) fn push_listing(text: &mut String, listing: ReportListing) {
    let strip = match listing {
        ReportListing::Units | ReportListing::Folders => None,
        ReportListing::Programs { strip } | ReportListing::Run { strip } => Some(strip),
    };
    if let Some(strip) = strip {
        // `strip --version` rather than `command -v`, so a `strip` that
        // cannot run counts as none.
        text.push_str(if strip {
            "if strip --version >/dev/null 2>&1; then strip=yes; else strip=none; echo strip-missing; fi\n"
        } else {
            "strip=keep\n"
        });
        text.push_str(STAGE);
    }
    text.push_str(
        "if [ -n \"$t\" ]; then\n  \
         for f in \"$t\"/*/.cargo-lock \"$t\"/*/*/.cargo-lock; do\n    \
         [ -f \"$f\" ] || continue\n    \
         p=${f%/.cargo-lock}\n    \
         p=${p#\"$t\"/}\n    \
         printf 'profile %s\\n' \"$p\"\n",
    );
    if matches!(listing, ReportListing::Programs { .. }) {
        text.push_str(PROGRAMS_OF_PROFILE);
    }
    text.push_str("  done\nfi\n");
    if matches!(listing, ReportListing::Run { .. }) {
        text.push_str(RUN_REPORT);
    }
}

/// The bytes of the hexadecimal text `text`.
pub(crate) fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect()
}
