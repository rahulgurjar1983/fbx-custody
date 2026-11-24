#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
[ -f "$here/ca_store.sh" ] || { echo "FAIL: $here/ca_store.sh is missing"; exit 1; }
. "$here/ca_store.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
fails=0
clean='./
etc/
etc/ssl/
etc/ssl/certs/
etc/ssl/openssl.cnf
etc/ssl/private/
usr/local/bin/fbx-custody-service
usr/share/doc/libssl3t64/copyright
var/lib/dpkg/status'
places=(
  etc/ssl/certs/002c0b4f.0
  etc/ssl/certs/ca-certificates.crt
  etc/ssl/cert.pem
  etc/ssl/ca-bundle.pem
  etc/ssl/certs.pem
  etc/pki/tls/certs/ca-bundle.crt
  etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem
  etc/ca-certificates/update.d/jks-keystore
  etc/ca-certificates.conf
  usr/share/ca-certificates/mozilla/ISRG_Root_X1.crt
  usr/local/share/ca-certificates/extra.crt
  usr/share/pki/ca-trust-source/anchors/root.pem
  var/lib/ca-certificates/ca-bundle.pem
  etc/openssl/certs/ca-certificates.crt
)
printf '%s\n' "$clean" > "$work/clean"
found="$(ca_store_files "$work/clean")"
if [ -n "$found" ]; then
  echo "FAIL a clean listing named: $found"
  fails=$((fails + 1))
fi
for place in "${places[@]}"; do
  printf '%s\n%s\n' "$clean" "$place" > "$work/one"
  found="$(ca_store_files "$work/one")"
  if [ "$found" != "$place" ]; then
    echo "FAIL a listing with $place named '$found', not it"
    fails=$((fails + 1))
  fi
done
if found="$(ca_store_files "$work/absent" 2>/dev/null)"; then
  echo "FAIL a listing that cannot be read passed as clean"
  fails=$((fails + 1))
fi
[ "$fails" = 0 ] || exit 1
echo "PASS: the CA store matcher names a file at each of ${#places[@]} places and none in a clean listing, and fails on a listing it cannot read"
