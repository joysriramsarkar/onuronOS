#!/usr/bin/env bash
# tools/mkdocs.sh — Build the developer book from the canonical docs/*.md pages.
#
# docs/src is *generated*: the script copies the canonical pages and writes
# SUMMARY.md, so the book cannot drift from docs/ (the old copy did: it still
# said "NilOS", claimed GPLv3 and documented libhybris as working). Run
# `tools/mkdocs.sh --check` in CI; it fails when a generated page is stale.
set -euo pipefail

TOP="$(cd "$(dirname "$0")/.." && pwd)"
cd "$TOP"

PAGES="architecture boot-process security hardware-support android-compatibility packaging development-plan release-verification roadmap"

write_summary() {
  cat > docs/src/SUMMARY.md <<'EOF'
# Summary

- [Architecture Overview](architecture.md)
- [Boot Process & Init](boot-process.md)
- [Security & Sandboxing](security.md)
- [Hardware Support & HAL](hardware-support.md)
- [Android Compatibility](android-compatibility.md)
- [Packaging & What Ships](packaging.md)
- [Development Plan](development-plan.md)
- [Release Verification](release-verification.md)
- [Roadmap & Milestones](roadmap.md)
EOF
}

check_sync() {
  local status=0 f
  for f in $PAGES; do
    if ! cmp -s "docs/$f.md" "docs/src/$f.md"; then
      echo "stale book source: docs/src/$f.md (run tools/mkdocs.sh)" >&2
      status=1
    fi
  done
  return "$status"
}

if [ "${1:-}" = "--check" ]; then
  check_sync
  exit $?
fi

if [ "${1:-}" = "--sync-only" ]; then
  for f in $PAGES; do cp "docs/$f.md" "docs/src/$f.md"; done
  write_summary
  exit 0
fi

echo "==> Syncing docs/src from docs/"
for f in $PAGES; do
  cp "docs/$f.md" "docs/src/$f.md"
done
write_summary

echo "==> Building mdBook & Rust API documentation"
if command -v mdbook >/dev/null 2>&1; then
  mdbook build docs/
else
  echo "[SKIP] mdbook not installed; generated sources are up to date"
fi
cargo doc --workspace --no-deps
echo "[OK] Documentation generated in target/doc and docs/book"
