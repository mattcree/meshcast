#!/usr/bin/env bash
# Set up browser screen sharing (MediaMTX + Caddy) on an Ubuntu VM, e.g. Oracle
# Cloud Always Free. Run on the VM, from this directory:
#
#   sudo ./setup.sh
#
# Asks for the public IP, a domain (defaults to a free <ip>.sslip.io name), and
# the streamer's username; generates a password unless you supply one. Re-running
# regenerates the config (and the password, unless PUBLISH_PASS is set).
#
# Non-interactive: PUBLIC_IP=1.2.3.4 DOMAIN=cast.example.com PUBLISH_USER=matt \
#                  PUBLISH_PASS=... sudo -E ./setup.sh
set -euo pipefail

cd "$(dirname "$0")"

die() { echo "error: $*" >&2; exit 1; }

[[ $EUID -eq 0 ]] || die "run with sudo"
# shellcheck disable=SC1091
. /etc/os-release
[[ ${ID:-} == ubuntu ]] || die "this script expects Ubuntu (got ${ID:-unknown}); pick the Canonical Ubuntu image"

ask() { # ask VAR "prompt" default
	local var=$1 prompt=$2 def=${3:-} val
	val=${!var:-}
	if [[ -z $val ]]; then
		read -r -p "$prompt${def:+ [$def]}: " val
		val=${val:-$def}
	fi
	printf -v "$var" '%s' "$val"
}

ask PUBLIC_IP "Public IPv4 of this VM (Oracle console → Instance → Public IP)"
[[ $PUBLIC_IP =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]] || die "not an IPv4 address: $PUBLIC_IP"
ask DOMAIN "Domain pointing at it" "${PUBLIC_IP//./-}.sslip.io"
ask PUBLISH_USER "Streamer username" "streamer"
[[ $PUBLISH_USER =~ ^[A-Za-z0-9_.-]+$ ]] || die "username: letters, digits, . _ - only"
[[ $PUBLISH_USER != any ]] || die "'any' is reserved"

GENERATED_PASS=0
if [[ -z ${PUBLISH_PASS:-} ]]; then
	PUBLISH_PASS=$(openssl rand -base64 18 | tr -d '/+=')
	GENERATED_PASS=1
fi
PASS_HASH="sha256:$(printf '%s' "$PUBLISH_PASS" | openssl dgst -binary -sha256 | openssl base64)"

echo "==> Installing Docker"
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq docker.io docker-compose-v2 iptables-persistent >/dev/null
systemctl enable --now docker

echo "==> Opening ports 80/tcp, 443/tcp, 8189/udp in the host firewall"
# Oracle's Ubuntu images ship iptables rules that REJECT everything except SSH;
# insert ACCEPTs ahead of that and persist them. (The Oracle *security list*
# must also allow these — see README.)
open_port() { # proto port
	iptables -C INPUT -p "$1" --dport "$2" -j ACCEPT 2>/dev/null ||
		iptables -I INPUT 1 -p "$1" --dport "$2" -j ACCEPT
}
open_port tcp 80
open_port tcp 443
open_port udp 8189
netfilter-persistent save >/dev/null

echo "==> Writing config"
sed -e "s|@PUBLISH_USER@|$PUBLISH_USER|" \
	-e "s|@PUBLISH_PASS_HASH@|$PASS_HASH|" \
	-e "s|@PUBLIC_IP@|$PUBLIC_IP|" \
	mediamtx.yml.template >mediamtx.yml
chmod 644 mediamtx.yml # holds only the password hash
printf 'DOMAIN=%s\n' "$DOMAIN" >.env

if ! getent ahostsv4 "$DOMAIN" | grep -q "^$PUBLIC_IP "; then
	echo "warning: $DOMAIN does not resolve to $PUBLIC_IP yet — HTTPS will fail until DNS is right" >&2
fi

echo "==> Starting"
docker compose pull -q
docker compose up -d

cat <<EOF

Done. (First HTTPS request may take ~30 s while the certificate is issued.)

  Stream (you):    https://$DOMAIN/go
  Watch (friends): https://$DOMAIN

  Username: $PUBLISH_USER
EOF
if [[ $GENERATED_PASS == 1 ]]; then
	echo "  Password: $PUBLISH_PASS    <- shown once, save it now"
else
	echo "  Password: (the one you supplied)"
fi
echo
echo "Logs: sudo docker compose -f $PWD/docker-compose.yml logs -f"
