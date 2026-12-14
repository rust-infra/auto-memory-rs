#!/usr/bin/env bash
# Regenerate tests/fixtures/documents/complex-report.pdf from the committed HTML.
#
# The PDF is committed so tests and CI never need Chrome. Run this only when the
# HTML source changes. Set CHROME to another Chrome/Chromium executable if needed.
# Regenerating can change page offsets and Chromium's embedded metadata; update the
# `a_complex_pdf_*` assertions in src/application/ingest.rs and tests/cli_ingest.rs
# when the extracted structure changes.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CHROME="${CHROME:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}"
HTML="$ROOT/scripts/fixtures/complex-report.html"
PDF="$ROOT/tests/fixtures/documents/complex-report.pdf"

if [[ ! -x "$CHROME" ]]; then
  echo "error: Chrome not found at $CHROME; set CHROME=/path/to/chrome" >&2
  exit 1
fi

"$CHROME" --headless=new --disable-gpu --no-pdf-header-footer \
  --print-to-pdf="$PDF" "file://$HTML"

echo "wrote $PDF"
