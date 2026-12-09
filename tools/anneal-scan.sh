#!/usr/bin/env bash
# Measure how much of this crate Google's Anneal verifier can reason about.
#
# Anneal (https://github.com/google/anneal) is an alpha formal verifier for
# Rust. Its full `cargo anneal verify` flow cannot run on this crate today (see
# docs/anneal-audit.md), so this script runs Anneal's own coverage scanner,
# `anneal-corpus-scan`, which compiles the crate through a rustc driver and
# reports, per function, which MIR constructs and unsafe operations block
# verification.
#
# Runs on Linux (or WSL). No Windows machine needed: the crate is type-checked
# for x86_64-pc-windows-msvc without linking.
#
# Usage: tools/anneal-scan.sh [output-dir]      (default: target/anneal-scan)
set -euo pipefail

ANNEAL_REV="${ANNEAL_REV:-ab2f53307d68f9c58b5b555c143e7e456eacc362}"
# Must match rustc_toolchain_channel in anneal's ci/miri_oracle_pin.json.
NIGHTLY="${ANNEAL_NIGHTLY:-nightly-2026-05-31}"
TARGET="x86_64-pc-windows-msvc"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
out="$(realpath -m "${1:-$root/target/anneal-scan}")"
cache="${XDG_CACHE_HOME:-$HOME/.cache}/tasksched-anneal/$ANNEAL_REV"
src="$cache/anneal"

echo "==> Toolchain $NIGHTLY (+ rustc-dev, $TARGET std)"
rustup toolchain install "$NIGHTLY" --profile minimal -c rustc-dev,llvm-tools-preview >/dev/null
rustup target add --toolchain "$NIGHTLY" "$TARGET" >/dev/null

if [ ! -d "$src/.git" ]; then
  echo "==> Fetching anneal @ $ANNEAL_REV"
  mkdir -p "$cache"
  git init -q "$src"
  git -C "$src" fetch -q --depth 1 https://github.com/google/anneal "$ANNEAL_REV"
  git -C "$src" checkout -q FETCH_HEAD
fi

echo "==> Building anneal-corpus-scan-driver"
cargo +"$NIGHTLY" build -q --release --locked \
  --manifest-path "$src/tools/anneal-corpus-scan/Cargo.toml" --features rustc-driver
driver="$src/tools/anneal-corpus-scan/target/release/anneal-corpus-scan-driver"
sysroot="$(rustc +"$NIGHTLY" --print sysroot)"

echo "==> Scanning tasksched (lib, $TARGET)"
rm -rf "$out"; mkdir -p "$out"
(
  cd "$root"
  LD_LIBRARY_PATH="$sysroot/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
  RUSTC_WRAPPER="$driver" \
  ANNEAL_CORPUS_SCAN_OUT="$out" \
  ANNEAL_CORPUS_SCAN_CRATES=tasksched \
  ANNEAL_CORPUS_SCAN_STOP=1 \
  CARGO_TARGET_DIR="$cache/target" \
    cargo +"$NIGHTLY" check -q --lib --target "$TARGET"
)

report="$(ls "$out"/tasksched.lib-*.json)"
echo "==> Report: $report"
python3 -I - "$report" <<'PY'
import collections, json, sys
d = json.load(open(sys.argv[1]))
fs = d["functions"]
print(f"functions scanned:         {len(fs)}")
print(f"lines scanned:             {d['scanned_loc']}")
print(f"lines directly admissible: {d['direct_admitted_loc']}")
print(f"lines fully admissible:    {d['transitive_admitted_loc']}")
print(f"crate-level blockers:      {', '.join(d['crate_level_blockers']) or 'none'}")
ok = [f["def_path"] for f in fs if f["transitive_admissible"]]
print(f"verifiable functions:      {len(ok)} {ok if ok else ''}")
ops = collections.Counter((o["op_class_id"], o["modeled_or_assumed"]) for f in fs for o in f["unsafe_ops"])
print("unsafe operations:")
for (k, m), n in ops.most_common():
    print(f"  {n:4}  {k} ({m})")
blk = collections.Counter(b for f in fs for b in f["direct_blockers"])
print("top blockers (functions affected):")
for b, n in blk.most_common(8):
    print(f"  {n:4}  {b}")
PY
