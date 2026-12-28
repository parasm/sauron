#!/bin/bash
# Type-checks the Windows build from a Mac (or Linux), so work on one platform can't
# silently break the other. No Windows SDK needed: C dependencies are "compiled" by a stub,
# which is enough for `cargo check` (nothing is ever linked or shipped from here).
#
#   scripts/check-windows.sh                 the whole app
#   scripts/check-windows.sh clipboard ...   only these feature crates (tests included)
#
# Needs: rustup target add x86_64-pc-windows-msvc
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
target=x86_64-pc-windows-msvc
stub="$root/target/windows-check-stubs"
mkdir -p "$stub"

cat > "$stub/cc" <<'EOF'
#!/bin/bash
out=""; prev=""
for a in "$@"; do
  case "$a" in
    --version|-version) echo "clang version 19.0.0"; exit 0;;
    -Fo*|/Fo*|-Fe*|/Fe*) out="${a:3}";;
  esac
  [ "$prev" = "-o" ] && out="$a"
  prev="$a"
done
if [ -n "$out" ]; then mkdir -p "$(dirname "$out")"; : > "$out"; exit 0; fi
exec clang "$@"
EOF
cat > "$stub/ar" <<'EOF'
#!/bin/bash
for a in "$@"; do case "$a" in -out:*|/out:*|-OUT:*|/OUT:*) : > "${a:5}"; exit 0;; esac; done
for a in "$@"; do case "$a" in *.lib|*.a) : > "$a"; exit 0;; esac; done
exit 0
EOF
chmod +x "$stub/cc" "$stub/ar"

export CC_x86_64_pc_windows_msvc="$stub/cc"
export CXX_x86_64_pc_windows_msvc="$stub/cc"
export AR_x86_64_pc_windows_msvc="$stub/ar"
export AWS_LC_SYS_PREBUILT_NASM=1

if [ $# -eq 0 ]; then
  cargo check --manifest-path "$root/Cargo.toml" --target "$target" --all-targets
else
  for crate in "$@"; do
    echo "== $crate"
    cargo check --manifest-path "$root/crates/$crate/Cargo.toml" --target "$target" --all-targets
  done
fi
