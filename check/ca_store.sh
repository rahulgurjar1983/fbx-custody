#!/usr/bin/env bash

ca_store_files() {
  local dirs='etc/ssl/certs|etc/pki|etc/ca-certificates|usr/share/ca-certificates|usr/local/share/ca-certificates|usr/share/pki|var/lib/ca-certificates|etc/openssl/certs'
  local files='etc/ssl/[^/]+\.pem|etc/ca-certificates\.conf'
  local status=0
  grep -E "^(\./)?((${dirs})/.*[^/]|${files})$" "$1" || status=$?
  [ "$status" -le 1 ] || return "$status"
}
