//! The compiler cache of one call (D-062, `docs/environment.md`, section
//! "Compiler cache").
//!
//! An `sccache` server inherits the `TMPDIR` and the mount namespace of the
//! call that starts it, and both end with that call. A server that outlived
//! its call therefore failed the next build. So each call has its own
//! server on its own socket, and stops it after the call.

use sha2::{Digest, Sha256};

use super::{
    remote_script::{CargoBuildEnv, ScriptCommand},
    shell_word::ShellWord,
};
use crate::limits::SCCACHE_STOP_GRACE;

/// Run as `sh -c <wrapper> sh <command...>` inside the dev shell and the
/// namespace. Without `sccache` as `RUSTC_WRAPPER` it becomes the command.
///
/// The stop runs detached, in its own session, so the signals that end the
/// call do not reach it, and after `GRACE` seconds: `sccache` reports a
/// compile as done before the writes to its remote cache levels end, and a
/// server that stops then loses them. It closes the workspace lock and the
/// standard streams, so neither the lock nor the SSH session waits for it.
const WRAPPER: &str = r#"w=${RUSTC_WRAPPER:-}
case ${w##*/} in
sccache) ;;
*) exec "$@" ;;
esac
if ! d=$(mktemp -d /var/tmp/cargo-offload-sccache.XXXXXXXX); then
  echo 'cargo-offload: cannot create a folder in /var/tmp; this build runs without sccache' >&2
  unset RUSTC_WRAPPER
  exec "$@"
fi
SCCACHE_SERVER_UDS=$d/s
export SCCACHE_SERVER_UDS
# The same path on each call: build scripts can track RUSTC_WRAPPER.
shim=$HOME/.cache/cargo-offload/rustc-env/HASH
if mkdir -p -- "$shim" && printf '%s' SHIM >"$shim/new.$$" && chmod 755 "$shim/new.$$" &&
  mv -f -- "$shim/new.$$" "$shim/sccache"; then
  OFFLOAD_SCCACHE=$w
  export OFFLOAD_SCCACHE
  RUSTC_WRAPPER=$shim/sccache
  export RUSTC_WRAPPER
else
  echo 'cargo-offload: cannot prepare the compiler cache wrapper; this build shares no cache entries with this machine' >&2
fi
stop_server() {
  detach=nohup
  if command -v setsid >/dev/null 2>&1; then detach=setsid; fi
  $detach sh -c 'if [ -e "$2/s" ]; then
  sleep "$3"
  SCCACHE_SERVER_UDS="$2/s" "$1" --stop-server
fi
rm -rf -- "$2"' sh "$w" "$d" GRACE </dev/null >/dev/null 2>&1 3<&- 9>&- &
}
trap stop_server EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
"$@" 3<&-
"#;

/// `command` with a compiler cache of its own: see [`WRAPPER`].
#[must_use]
pub fn with_compiler_cache(command: ScriptCommand, build_env: &CargoBuildEnv) -> ScriptCommand {
    let word = |text: &str| ShellWord::quote(text).expect("fixed text holds no NUL byte");
    let shim = build_env.rustc_shim();
    let hash: String = Sha256::digest(shim.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    // The shim goes in last, so no placeholder matches inside its values.
    let wrapper = WRAPPER
        .replace("GRACE", &SCCACHE_STOP_GRACE.as_secs().to_string())
        .replace("HASH", &hash)
        .replace("SHIM", word(&shim).as_str());
    ScriptCommand::new(word("sh"))
        .arg(word("-c"))
        .arg(word(&wrapper))
        .arg(word("sh"))
        .args(command.words().iter().cloned())
}
