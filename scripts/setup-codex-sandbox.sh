#!/usr/bin/env bash
# Let Codex's bubblewrap sandbox start on Ubuntu 24.04, which restricts
# unprivileged user namespaces (kernel.apparmor_restrict_unprivileged_userns=1).
#
# Installs the distribution's bubblewrap and loads Ubuntu's own, unmodified
# bwrap-userns-restrict profile. /usr/bin/bwrap may then open a user namespace,
# its children keep no capabilities, and every other process stays restricted:
# the sysctl is left as it is.
#
# Needs root. Both files live on the root disk, so run this again after the
# instance is replaced. python/reality refuses Codex scenarios with tool steps
# until the sandbox starts, so a missing setup costs no model runs.
set -euo pipefail

work="$(mktemp -d)"
trap 'rm -rf "${work}"' EXIT

sudo apt-get install -y --no-install-recommends bubblewrap
(cd "${work}" && apt-get download apparmor-profiles)
dpkg-deb -x "${work}"/apparmor-profiles_*.deb "${work}/package"
sudo install -m 0644 -o root -g root \
  "${work}/package/usr/share/apparmor/extra-profiles/bwrap-userns-restrict" \
  /etc/apparmor.d/bwrap-userns-restrict
sudo apparmor_parser -r /etc/apparmor.d/bwrap-userns-restrict

codex sandbox -- true
echo "the Codex sandbox starts"
