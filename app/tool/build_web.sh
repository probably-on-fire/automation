#!/usr/bin/env bash
# Builds the Aired app for a browser, to be served by Aired (or the pretend station) at /app/.
#
#   tool/build_web.sh [OUTPUT_FOLDER]
#
# The folder it makes (default: build/web) is what `aired-mock --app-dir FOLDER` serves.
#
# - Base path /app/ (contract: Aired serves the app there).
# - Nothing is fetched from the internet when the app runs: the drawing code (CanvasKit) and
#   the font are in the folder (--no-web-resources-cdn), no service worker is registered,
#   and web/flutter_bootstrap.js points the font fallback at this folder too.
# - Built without code that needs 'unsafe-eval' (--csp).
# - Nothing is downloaded by this script: `flutter build` runs with --no-pub.
#
# The FLUTTER variable names the flutter tool (default: flutter on the PATH).
set -euo pipefail

cd "$(dirname "$0")/.."
FLUTTER="${FLUTTER:-flutter}"
OUT="${1:-build/web}"

nice -n 15 "$FLUTTER" build web --release --no-pub \
  --base-href /app/ \
  --no-web-resources-cdn \
  --csp \
  --no-source-maps \
  --no-wasm-dry-run \
  --output "$OUT"

# Not needed by this build (it draws with CanvasKit, compiled to JavaScript):
# - the other drawing engines, used only by a WebAssembly build of the app or by a
#   setting this app does not use;
# - the symbol files, used only to read crash traces of the drawing code;
# - flutter.js on its own (its text is inside flutter_bootstrap.js) and its source map.
rm -f "$OUT"/canvaskit/skwasm* "$OUT"/canvaskit/wimp* \
      "$OUT"/canvaskit/webparagraph/* \
      "$OUT"/canvaskit/*.symbols "$OUT"/canvaskit/*/*.symbols \
      "$OUT"/flutter.js "$OUT"/flutter.js.map "$OUT"/.last_build_id
rmdir "$OUT"/canvaskit/webparagraph 2>/dev/null || true

# Checks on what was built. Each failure names what is wrong.
fail() { echo "build_web: $1" >&2; exit 1; }
[ -f "$OUT/index.html" ] || fail "no index.html was built"
[ -f "$OUT/main.dart.js" ] || fail "no main.dart.js was built"
[ -f "$OUT/canvaskit/canvaskit.wasm" ] || fail "CanvasKit is not in the folder"
[ -f "$OUT/canvaskit/chromium/canvaskit.wasm" ] || fail "CanvasKit for Chromium is not in the folder"
grep -q '<base href="/app/">' "$OUT/index.html" || fail "index.html does not have the base path /app/"
grep -q '"useLocalCanvasKit":true' "$OUT/flutter_bootstrap.js" \
  || fail "the build would fetch CanvasKit from the internet"
grep -q 'fontFallbackBaseUrl' "$OUT/flutter_bootstrap.js" \
  || fail "the build would fetch fonts from the internet"
grep -q '"family":"Roboto"' "$OUT/assets/FontManifest.json" \
  || fail "the font is not in the folder"
if grep -qi '<script[^>]*>[^<]' "$OUT/index.html"; then fail "index.html has an inline script"; fi
if grep -Eqi '(src|href)="https?://' "$OUT/index.html"; then fail "index.html loads something from another server"; fi

echo "Built $OUT ($(du -sh "$OUT" | cut -f1)). Serve it with: aired-mock --app-dir $OUT"
