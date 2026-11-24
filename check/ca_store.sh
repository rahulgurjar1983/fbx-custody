#!/usr/bin/env bash

ca_store_files() {
  local dirs='etc/ssl/certs|etc/pki|etc/ca-certificates|usr/share/ca-certificates|usr/local/share/ca-certificates|usr/share/pki|var/lib/ca-certificates|etc/openssl/certs'
  local files='etc/ssl/[^/]+\.pem|etc/ca-certificates\.conf'
  grep -E "^(\./)?((${dirs})/.*[^/]|${files})$" "$1" || true
}
