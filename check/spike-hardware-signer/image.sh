#!/usr/bin/env bash
set -euo pipefail
printf 'Types: deb\nURIs: http://snapshot.debian.org/archive/debian/%s\nSuites: trixie trixie-updates\nComponents: main\nSigned-By: /usr/share/keyrings/debian-archive-keyring.gpg\nCheck-Valid-Until: no\n' "$SNAPSHOT" > /etc/apt/sources.list.d/debian.sources
apt-get -o Acquire::Retries=5 update
apt-get install -y --no-install-recommends libsdl2-2.0-0 libsdl2-image-2.0-0 libsdl3-0 libsdl3-image0 libusb-1.0-0 binutils procps
apt-get clean
rm -rf /var/lib/apt/lists/*
dpkg-query -W -f '${Package}=${Version}\n' libsdl2-2.0-0 libsdl2-image-2.0-0 libsdl3-0 libsdl3-image0 libusb-1.0-0 binutils procps
