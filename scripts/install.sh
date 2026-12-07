#!/usr/bin/env bash
#
# Install the `auto-memory` binary from a GitHub release.
#
#   ./scripts/install.sh                     # latest release
#   ./scripts/install.sh --version v0.1.0
#   ./scripts/install.sh --prefix /usr/local # default: ~/.local/bin
#
# A release asset is downloadable anonymously when the repository is public. When it is
# not, set GITHUB_TOKEN (or GH_TOKEN) to a token with `Contents: Read`: the script then
# resolves the asset through the API instead, which is the only route that works for a
# private repository. Without a token it uses the public download URL and reports the
# failure rather than guessing.
#
# Only the binary ships. ONNX Runtime is resolved at run time (see
# `.github/workflows/release.yml`), so semantic search needs it installed separately —
# `auto-memory doctor` reports whether it was found.
#
# `--with-embeddings` provisions the other two halves a fresh machine lacks: the ONNX
# Runtime wheel and the quantized embedding model, then builds the vector index.

set -euo pipefail

REPO="${AUTO_MEMORY_REPO:-rust-infra/auto-memory-rs}"
PREFIX="${PREFIX:-$HOME/.local/bin}"
VERSION=""
DRY_RUN=0
WITH_EMBEDDINGS=0

# The runtime version the reference vectors were captured with (`docs/reference.md` §6f);
# a different wheel is fine to pass, but it may drift.
ORT_VERSION="${AUTO_MEMORY_ORT_VERSION:-1.29.0}"
MODEL_REPO="qdrant/bge-small-en-v1.5-onnx-q"
MODEL_FILES="model_optimized.onnx config.json tokenizer.json tokenizer_config.json special_tokens_map.json"
# `HF_ENDPOINT` is the documented knob for a mirror (for example
# `https://hf-mirror.com` where huggingface.co is not reachable).
MODEL_ENDPOINT="${HF_ENDPOINT:-https://huggingface.co}"

usage() {
    # Everything between the shebang and the first blank line is the header; reading it
    # by pattern rather than by line number means editing the comment cannot silently
    # truncate `--help`. That blank line is included, so the heredoc does not repeat it.
    sed -n '3,/^$/p' "$0" | sed 's/^# \{0,1\}//'
    cat <<'EOF'
Options:
  --version <tag>   Release tag to install (default: the latest release)
  --prefix <dir>    Where to put the binary (default: $PREFIX or ~/.local/bin)
  --repo <owner/repo>
  --with-embeddings Install ONNX Runtime and the embedding model, then reindex, so
                    semantic search works on this machine (needs Python 3.11+ or uv,
                    plus network)
  --dry-run         Print what would happen, download nothing
  -h, --help        This message
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --version) VERSION="${2:?--version needs a tag}"; shift 2 ;;
        --prefix) PREFIX="${2:?--prefix needs a directory}"; shift 2 ;;
        --repo) REPO="${2:?--repo needs owner/name}"; shift 2 ;;
        --with-embeddings) WITH_EMBEDDINGS=1; shift ;;
        --dry-run) DRY_RUN=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "unknown option: $1" >&2; usage >&2; exit 2 ;;
    esac
done

die() { echo "install: $*" >&2; exit 1; }

# --- platform -----------------------------------------------------------------
#
# The asset names match the target triples the release workflow builds, so the detection
# here is the same mapping the workflow's matrix uses.
detect_target() {
    local os arch
    os="$(uname -s)"
    arch="$(uname -m)"
    case "$os" in
        Linux) os_part="unknown-linux-gnu" ;;
        Darwin) os_part="apple-darwin" ;;
        *) die "unsupported OS '$os'; download the release archive by hand" ;;
    esac
    case "$arch" in
        x86_64|amd64) arch_part="x86_64" ;;
        aarch64|arm64) arch_part="aarch64" ;;
        *) die "unsupported architecture '$arch'; download the release archive by hand" ;;
    esac
    TARGET="${arch_part}-${os_part}"
}

# --- download -----------------------------------------------------------------
#
# `curl` is assumed present: this script exists for the manual install path, and every
# platform it supports ships curl.
download() {
    local url="$1" out="$2" accept="${3:-}"
    # Keep the curl flags in the array so it is never empty: macOS ships bash 3.2, which
    # treats `"${empty[@]}"` as an unbound variable under `set -u`.
    local -a args=(-fsSL --connect-timeout 15 --retry 3 --retry-delay 2)
    [ -n "${TOKEN:-}" ] && args+=(-H "Authorization: Bearer $TOKEN")
    [ -n "$accept" ] && args+=(-H "Accept: $accept")
    curl "${args[@]}" -o "$out" "$url"
}

# The newest release tag from the API, authenticated when a token is set. This is the
# only route that works for a private repository, and the fallback when the web host
# is unreachable but `api.github.com` answers.
api_latest_tag() {
    local -a args=(-fsSL --connect-timeout 15 --retry 2)
    [ -n "${TOKEN:-}" ] && args+=(-H "Authorization: Bearer $TOKEN")
    curl "${args[@]}" "https://api.github.com/repos/$REPO/releases/latest" 2>/dev/null |
        sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -1
}

# The tag of the newest release.
#
# The `/releases/latest` redirect is tried first because it costs no API quota. It goes
# through the web host, though, which some networks block while `api.github.com` still
# answers — so an empty result falls back to the API rather than failing the default
# install and asking for `--version`.
latest_tag() {
    if [ -n "${TOKEN:-}" ]; then
        api_latest_tag
        return
    fi
    local effective
    effective="$(curl -fsSLI --connect-timeout 15 --max-time 30 -o /dev/null \
        -w '%{url_effective}' "https://github.com/$REPO/releases/latest" 2>/dev/null || true)"
    # No redirect means no release (or a private repository): the effective URL is still
    # `…/releases/latest`, and its last segment is not a tag.
    case "$effective" in
        */releases/latest|'') api_latest_tag ;;
        *) printf '%s' "${effective##*/}" ;;
    esac
}

# Release asset URLs for `$ASSET`.
#
# A private repository 404s on the `releases/download` path, so with a token the asset is
# resolved through the API and fetched by id with `Accept: application/octet-stream`.
asset_url() {
    local asset="$1"
    if [ -n "${TOKEN:-}" ]; then
        local id
        id="$(curl -fsSL -H "Authorization: Bearer $TOKEN" \
            "https://api.github.com/repos/$REPO/releases/tags/$VERSION" |
            python3 -c '
import json, sys
want = sys.argv[1]
for asset in json.load(sys.stdin).get("assets", []):
    if asset["name"] == want:
        print(asset["id"])
        break
' "$asset")"
        [ -n "$id" ] || return 1
        printf 'https://api.github.com/repos/%s/releases/assets/%s' "$REPO" "$id"
    else
        printf 'https://github.com/%s/releases/download/%s/%s' "$REPO" "$VERSION" "$asset"
    fi
}

# --- main ---------------------------------------------------------------------
detect_target
TOKEN="${GITHUB_TOKEN:-${GH_TOKEN:-}}"

if [ -z "$VERSION" ]; then
    VERSION="$(latest_tag)"
    [ -n "$VERSION" ] || die "could not resolve the latest release of $REPO (no release yet, or a private repository without GITHUB_TOKEN — or pass --version)"
fi

ASSET="auto-memory-${TARGET}.tar.gz"

echo "repository: $REPO"
echo "release:    $VERSION"
echo "target:     $TARGET"
echo "asset:      $ASSET"
echo "install to: $PREFIX/auto-memory"
[ -n "$TOKEN" ] || echo "token:      none (public download path)"

if [ "$DRY_RUN" = 1 ]; then
    if [ "$WITH_EMBEDDINGS" = 1 ]; then
        echo "would provision ONNX Runtime $ORT_VERSION, $MODEL_REPO, and rebuild the vector index"
    fi
    exit 0
fi

workdir="$(mktemp -d)"
trap 'rm -rf "$workdir"' EXIT

echo "downloading…"
# A 404 here has three causes that need different answers, and "could not download"
# covers none of them: the release may exist with no assets yet (a tag pushed before
# the workflow finished, or a release created by hand), the tag may not exist at all,
# or the repository may be private. Ask the API which one it is before dying. The asset
# itself redirects to a CDN, so network failures are retried and reported with curl's
# own message rather than being mistaken for a missing release.
download_asset() {
    local asset="$1" out="$2" err url
    url="$(asset_url "$asset")" ||
        die "could not resolve $asset in release $VERSION (check the tag, or set GITHUB_TOKEN for a private repository)"
    if err="$(download "$url" "$out" "application/octet-stream" 2>&1)"; then
        return 0
    fi
    err="${err##*$'\n'}"
    # A failed API call must fall through to the diagnostic below, not abort the script
    # silently: under `set -e` the pipeline inside the substitution would exit 1.
    local count
    count="$(release_asset_count || true)"
    case "$count" in
        '') die "could not download $asset from release $VERSION: ${err:-no error detail} (check the tag, or set GITHUB_TOKEN for a private repository)" ;;
        0)  die "release $VERSION of $REPO exists but publishes no assets — the release workflow has not run or failed. Build from source: cargo install --path . (or --git)" ;;
        *)  die "could not download $asset from release $VERSION after retries ($count assets present): ${err:-no error detail}" ;;
    esac
}

# Number of assets on the named release, or empty when the release itself is missing.
# Best-effort: any API failure yields empty, which the caller reads as "unknown".
release_asset_count() {
    if [ -n "${TOKEN:-}" ]; then
        curl -fsSL -H "Authorization: Bearer $TOKEN" \
            "https://api.github.com/repos/$REPO/releases/tags/$VERSION" 2>/dev/null |
            python3 -c 'import json,sys; print(len(json.load(sys.stdin).get("assets", [])))' 2>/dev/null
    else
        curl -fsSL "https://api.github.com/repos/$REPO/releases/tags/$VERSION" 2>/dev/null |
            python3 -c 'import json,sys; print(len(json.load(sys.stdin).get("assets", [])))' 2>/dev/null
    fi
}

# --- semantic search ------------------------------------------------------------
#
# The release archive is the binary alone: ONNX Runtime is loaded at run time and the
# quantized model is read from a fastembed cache, so a fresh machine starts text-only.
# `--with-embeddings` fills both gaps in the layouts the binary searches — the runtime
# next to the binary (`<prefix>/lib`) and the model under the port's own cache
# (`~/.cache/auto-memory/models`) — then builds the vector index.
#
# `ok` / `fail` / `missing` for one `doctor` check.
doctor_status() {
    "$PREFIX/auto-memory" doctor --json 2>/dev/null |
        python3 -c '
import json, sys
name = sys.argv[1]
for check in json.load(sys.stdin).get("checks", []):
    if check.get("name") == name:
        print(check.get("status", "fail"))
        break
else:
    print("missing")
' "$1"
}

# ONNX Runtime 1.29 publishes wheels for Python 3.11+ only. The macOS system Python is
# older (3.9), so prefer a compatible interpreter and fall back to uv's managed Python
# instead of failing inside pip with "no matching distribution".
python_supports_onnx_runtime() {
    "$1" -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 11) else 1)' \
        >/dev/null 2>&1
}

install_onnx_runtime() {
    local dir tmp
    dir="$(dirname "$PREFIX")/lib"
    if [ "$(doctor_status onnx_runtime)" = ok ]; then
        echo "onnx runtime: found"
        return 0
    fi
    echo "onnx runtime: installing $ORT_VERSION from PyPI"
    tmp="$(mktemp -d "$workdir/ort.XXXXXX")"
    if command -v python3 >/dev/null 2>&1 && python_supports_onnx_runtime python3; then
        python3 -m pip --version >/dev/null 2>&1 ||
            die "python3 has no pip; install pip or uv (uv can fetch Python 3.12) to install ONNX Runtime"
        python3 -m pip install --quiet --no-deps --target "$tmp" "onnxruntime==$ORT_VERSION" ||
            die "pip could not install onnxruntime==$ORT_VERSION — install it by hand and copy its capi libraries into $dir (or set ORT_DYLIB_PATH)"
    elif command -v uv >/dev/null 2>&1; then
        echo "python3 is older than 3.11; using uv-managed Python 3.12"
        uv python install 3.12 >/dev/null 2>&1 ||
            die "uv could not install Python 3.12 — run 'uv python install 3.12' by hand and retry"
        uv pip install --quiet --no-deps --python 3.12 --target "$tmp" "onnxruntime==$ORT_VERSION" ||
            die "uv could not install onnxruntime==$ORT_VERSION — install it by hand and copy its capi libraries into $dir (or set ORT_DYLIB_PATH)"
    else
        die "--with-embeddings needs Python >= 3.11 (onnxruntime $ORT_VERSION publishes 3.11+ wheels); install python3.12 or uv"
    fi
    mkdir -p "$dir"
    # The wheel carries the versioned library plus provider stubs beside it; the binary's
    # scanner ignores the stubs and picks the highest `libonnxruntime.<version>`.
    cp -f "$tmp"/onnxruntime/capi/libonnxruntime* "$dir"/ ||
        die "the onnxruntime wheel has no capi/libonnxruntime* under $tmp"
}

download_model_file() {
    local file="$1" out="$2" url
    local -a args=(-fsSL --connect-timeout 15 --retry 2)
    [ -n "${HF_TOKEN:-}" ] && args+=(-H "Authorization: Bearer $HF_TOKEN")
    # Fail fast on a blocked host instead of hanging on the 300 s default connect
    # timeout; the mirror is the usual fix and `HF_ENDPOINT` is how it is named.
    url="${MODEL_ENDPOINT%/}/$MODEL_REPO/resolve/main/$file"
    if curl "${args[@]}" -o "$out" "$url" 2>/dev/null; then
        return 0
    fi
    # huggingface.co is intermittently unreachable; retry through the public mirror
    # unless the caller pinned an endpoint of their own.
    if [ -z "${HF_ENDPOINT:-}" ] && [ "$MODEL_ENDPOINT" = "https://huggingface.co" ]; then
        echo "huggingface.co unreachable; retrying $file via https://hf-mirror.com" >&2
        MODEL_ENDPOINT="https://hf-mirror.com"
        url="${MODEL_ENDPOINT%/}/$MODEL_REPO/resolve/main/$file"
        curl "${args[@]}" -o "$out" "$url" 2>/dev/null && return 0
    fi
    return 1
}

install_embedding_model() {
    local root snapshot tmp file
    root="$HOME/.cache/auto-memory/models"
    snapshot="$root/models--qdrant--bge-small-en-v1.5-onnx-q/snapshots/main"
    if [ -f "$snapshot/model_optimized.onnx" ]; then
        echo "embedding model: found"
        return 0
    fi
    echo "embedding model: downloading $MODEL_REPO (~130 MB)"
    tmp="$(mktemp -d "$workdir/model.XXXXXX")"
    for file in $MODEL_FILES; do
        download_model_file "$file" "$tmp/$file" ||
            die "could not download $file from $MODEL_ENDPOINT — set HF_ENDPOINT to a reachable mirror (e.g. https://hf-mirror.com) or HF_TOKEN if the repository is gated"
    done
    mkdir -p "$(dirname "$snapshot")"
    rm -rf "$snapshot"
    mv "$tmp" "$snapshot"
}

setup_embeddings() {
    command -v python3 >/dev/null 2>&1 ||
        die "--with-embeddings needs python3"
    if ! python3 -m pip --version >/dev/null 2>&1 && ! command -v uv >/dev/null 2>&1; then
        die "--with-embeddings needs pip or uv to fetch the ONNX Runtime wheel"
    fi

    echo "semantic search: provisioning"
    install_onnx_runtime
    install_embedding_model

    [ "$(doctor_status onnx_runtime)" = ok ] ||
        die "ONNX Runtime is still not discoverable; set ORT_DYLIB_PATH to the library"
    [ "$(doctor_status model_cache)" = ok ] ||
        die "the model cache is still not discoverable; set AUTO_MEMORY_MODEL_CACHE"

    echo "vector index: rebuilding"
    "$PREFIX/auto-memory" reindex --embeddings ||
        echo "note: no registered project to reindex yet — run 'auto-memory reindex --embeddings' once a vault is registered"
    echo "semantic search: ready (restart any running MCP client to pick it up)"
}

download_asset "$ASSET" "$workdir/$ASSET"
download_asset SHA256SUMS "$workdir/SHA256SUMS"

# Verify before anything is unpacked or installed.
#
# The checksum file covers every platform's archive, so only this one's line is used.
# That also keeps the check portable: macOS has no `sha256sum`, and `shasum -c` has no
# `--ignore-missing` for the archives that were not downloaded.
digest() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | cut -d' ' -f1
    else
        die "no sha256sum or shasum available to verify the download"
    fi
}

expected="$(awk -v a="./$ASSET" -v b="$ASSET" '$2 == a || $2 == b { print $1 }' \
    "$workdir/SHA256SUMS")"
[ -n "$expected" ] || die "SHA256SUMS has no entry for $ASSET"
actual="$(digest "$workdir/$ASSET")"
[ "$expected" = "$actual" ] ||
    die "checksum mismatch for $ASSET (expected $expected, got $actual)"

tar -xzf "$workdir/$ASSET" -C "$workdir"
staged="$(find "$workdir" -maxdepth 2 -type f -name auto-memory -print -quit)"
[ -n "$staged" ] || die "$ASSET did not contain an auto-memory binary"

mkdir -p "$PREFIX"
# Install by rename so a partially written file is never on PATH.
install -m 0755 "$staged" "$PREFIX/.auto-memory.new"
mv -f "$PREFIX/.auto-memory.new" "$PREFIX/auto-memory"

echo "installed $("$PREFIX/auto-memory" --version)"
if [ "$WITH_EMBEDDINGS" = 1 ]; then
    setup_embeddings
fi
case ":$PATH:" in
    *":$PREFIX:"*) ;;
    *) echo "note: $PREFIX is not on PATH — add it, e.g. export PATH=\"$PREFIX:\$PATH\"" ;;
esac
