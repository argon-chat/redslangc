#!/usr/bin/env bash
# Run a build or test against the patches in this checkout, including unpublished ones.
set -euo pipefail

crt=${1:-}
if [[ "$crt" != mt && "$crt" != md || $# -lt 2 ]]; then
  echo "usage: scripts/with-slang.sh mt|md COMMAND [ARG...]" >&2
  exit 2
fi
shift
cd "$(dirname "$0")/.."
root=$PWD
case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*)
    root=$(cygpath -m "$root")
    # Git Bash puts its own link.exe ahead of MSVC's.
    if command -v cl.exe >/dev/null; then
      export PATH="$(dirname "$(command -v cl.exe)"):$PATH"
    fi
    ;;
esac
version=$(sed -n 's/^const SLANG_VERSION: &str = "\(.*\)";/\1/p' crates/redslang/build.rs)
hash=$(cat patches/slang/*.patch | git hash-object --stdin | cut -c1-8)
if grep -Fq "/slang-v$version-$hash\"" crates/redslang/build.rs; then
  exec "$@"
fi

out="$root/debug/slang-$version-$hash-$crt"
if [[ ! -f "$out/VERSION" || "$(cat "$out/VERSION")" != "$version+redslang.$hash" ]]; then
  bash scripts/build-slang.sh "v$version" "$root/debug/slang-work-$version-$hash" "$out" "$crt"
fi
export REDSLANG_SLANG_DIR="$out"
exec "$@"
