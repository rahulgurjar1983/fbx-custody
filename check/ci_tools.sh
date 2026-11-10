#!/usr/bin/env bash
set -euo pipefail
shopt -s inherit_errexit

for v in UV_VERSION UV_SHA256 PYTHON_VERSION FBX_CI_TARGET; do
  [ -n "${!v:-}" ] || { echo "$v is required" >&2; exit 1; }
done
case "$FBX_CI_TARGET" in main | pr) ;; *) echo "FBX_CI_TARGET must be main or pr" >&2; exit 1 ;; esac
for t in curl sha256sum tar du find; do
  command -v "$t" >/dev/null || { echo "$t is required" >&2; exit 1; }
done

here="$(cd "$(dirname "$0")" && pwd)"
tools="${FBX_CI_TOOLS:-$HOME/.cache/fbx-custody-ci}"
run="${RUNNER_TEMP:-$(mktemp -d)}/fbx-custody-ci"
rm -rf "$run"
mkdir -p "$tools/downloads" "$run"

url="https://github.com/astral-sh/uv/releases/download/$UV_VERSION/uv-x86_64-unknown-linux-gnu.tar.gz"
uv_tar="$tools/downloads/uv-$UV_VERSION.tar.gz"
if [ ! -f "$uv_tar" ]; then
  curl -sSfL --retry 40 --retry-all-errors --retry-delay 20 --retry-max-time 900 -o "$uv_tar.part" "$url" \
    || { rm -f "$uv_tar.part"; echo "could not download $url" >&2; exit 1; }
  mv "$uv_tar.part" "$uv_tar"
fi
echo "$UV_SHA256  $uv_tar" | sha256sum -c --quiet - \
  || { rm -f "$uv_tar"; echo "$url does not have the pinned SHA-256" >&2; exit 1; }
tar -xzf "$uv_tar" -C "$run"
uv="$run/uv-x86_64-unknown-linux-gnu/uv"
"$uv" --version | grep -qF "uv $UV_VERSION " || { echo "$uv is not uv $UV_VERSION" >&2; exit 1; }

export UV_PYTHON_INSTALL_DIR="$tools/python" UV_CACHE_DIR="$tools/uv-cache" UV_HTTP_RETRIES=20
"$uv" python install --quiet "$PYTHON_VERSION"
venv="$run/venv"
"$uv" venv --quiet --python "$PYTHON_VERSION" --python-preference only-managed "$venv"
"$uv" pip install --quiet --require-hashes --python "$venv/bin/python" -r "$here/ci-requirements.txt"
"$venv/bin/python3" --version | grep -qxF "Python $PYTHON_VERSION" \
  || { echo "$venv/bin/python3 is not Python $PYTHON_VERSION" >&2; exit 1; }

target="$tools/target-$FBX_CI_TARGET"
stamp="$tools/target-$FBX_CI_TARGET.sized"
if [ -d "$target" ] && { [ ! -f "$stamp" ] || [ -n "$(find "$stamp" -mmin +1440)" ]; }; then
  if [ "$(du -s --block-size=1G "$target" | cut -f1)" -gt 40 ]; then
    rm -rf "$target"
  fi
  touch "$stamp"
fi

if [ -n "${GITHUB_PATH:-}" ]; then
  echo "$venv/bin" >> "$GITHUB_PATH"
fi
if [ -n "${GITHUB_ENV:-}" ]; then
  echo "CARGO_TARGET_DIR=$target" >> "$GITHUB_ENV"
fi
echo "PASS: uv $UV_VERSION from its checked tarball, Python $PYTHON_VERSION with hash-checked PyYAML, target $target"
