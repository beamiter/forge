#!/usr/bin/env bash
set -euo pipefail

# These jobs run Ubuntu 24.04 x64. Avoid the hosted Azure mirror list:
# its Release fallback can still leave package-index requests on a stalled mirror.
# shellcheck source=/dev/null
. /etc/os-release
if [[ ${ID:-} != ubuntu || ${VERSION_CODENAME:-} != noble || $(dpkg --print-architecture) != amd64 ]]; then
  echo 'Native CI dependency bootstrap requires Ubuntu noble amd64.' >&2
  exit 1
fi
budget=${FORGE_NATIVE_APT_BUDGET_SECONDS:-390}
if [[ ! $budget =~ ^[1-9][0-9]{0,2}$ ]] || (( budget < 30 || budget > 630 )) || (( $# == 0 )); then
  echo 'Supply packages and a native APT budget of 30 to 630 seconds.' >&2
  exit 1
fi
keyring=/usr/share/keyrings/ubuntu-archive-keyring.gpg
[[ -r $keyring ]] || { echo 'Ubuntu archive signing keyring is unavailable.' >&2; exit 1; }
sources=$(mktemp --suffix=.sources)
trap 'rm -f -- "$sources"' EXIT
cat > "$sources" <<EOF
Types: deb
URIs: https://archive.ubuntu.com/ubuntu
Suites: noble noble-updates noble-backports
Components: main restricted universe multiverse
Architectures: amd64
Signed-By: $keyring

Types: deb
URIs: https://security.ubuntu.com/ubuntu
Suites: noble-security
Components: main restricted universe multiverse
Architectures: amd64
Signed-By: $keyring
EOF
options=(-o "Dir::Etc::sourcelist=$sources" -o Dir::Etc::sourceparts=-
  -o Acquire::Retries=1 -o Acquire::http::Timeout=15 -o Acquire::https::Timeout=15
  -o Acquire::AllowInsecureRepositories=false -o Acquire::AllowDowngradeToInsecureRepositories=false
  -o APT::Get::AllowUnauthenticated=false -o DPkg::Lock::Timeout=15)
deadline=$((SECONDS + budget))
# Bound the whole bootstrap, not each individual mirror/index request.
sudo -n timeout --kill-after=5s "${budget}s" apt-get "${options[@]}" -o APT::Update::Error-Mode=any update
remaining=$((deadline - SECONDS))
(( remaining > 0 )) || { echo 'Native APT bootstrap budget exhausted.' >&2; exit 1; }
sudo -n timeout --kill-after=5s "${remaining}s" apt-get "${options[@]}" install --yes --no-install-recommends -- "$@"
