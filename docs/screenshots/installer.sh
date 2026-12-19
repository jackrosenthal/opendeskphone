#!/usr/bin/env bash
# Takes the screenshots of the installer page (docs/src/content/docs/
# installer.md): runs odp-installer against the stand-ins of
# tools/installer/src/demo.rs, and records the terminal with VHS.
#
# The run is a user's on a LAN of documentation addresses, built of
# network namespaces in a rootless user namespace: a namespace for each
# device and one for the computer, on a bridge in the router's namespace,
# which also holds GitHub.  The computer's /etc/hosts sends api.github.com
# and github.com to the stand-in for GitHub, and the user's home is
# /home/alex.
set -euo pipefail

repo="$(git -C "$(dirname "$0")" rev-parse --show-toplevel)"

if [ "${1-}" != lan ]; then
  cd "$repo/tools/installer"
  cargo build --release
  tests="$(cargo test --no-run --message-format=json |
    grep '"test":true' | grep -o '"executable":"[^"]*"' | cut -d'"' -f4)"
  demo="$(mktemp -d)"
  trap 'rm -rf "$demo"' EXIT
  nix shell --inputs-from "$repo" nixpkgs#vhs nixpkgs#iproute2 -c \
    unshare --user --map-root-user --net --mount --pid --fork --mount-proc \
    "$repo/docs/screenshots/installer.sh" lan "$demo" "$tests"
  cp "$demo"/shots/*.png "$repo/docs/src/content/docs/assets/installer/"
  exit
fi

# In the namespaces, as their root; leaving ends every process here.
demo=$2
tests=$3
trap 'exit 130' INT TERM

ip link set lo up
ip link add lan type bridge
ip addr add 192.0.2.1/24 brd + dev lan
ip link set lan up
ip addr add 203.0.113.10/32 dev lo
echo '203.0.113.10 api.github.com github.com' >"$demo/hosts"
echo 'hosts: files' >"$demo/nsswitch.conf"
mount --bind "$demo/hosts" /etc/hosts
mount --bind "$demo/nsswitch.conf" /etc/nsswitch.conf

# A host on the LAN: a namespace with the address and MAC on eth0, or on
# the interface that the third argument names.  Sets $ns.
host() {
  local address=$1 mac=$2 interface=${3:-eth0} pid
  unshare --net sleep infinity &
  pid=$!
  ns=/proc/$pid/ns/net
  until [ "$(readlink "$ns")" != "$(readlink /proc/self/ns/net)" ]; do sleep 0.1; done
  ip link add "v$address" type veth peer name "$interface" address "$mac" netns "$pid"
  ip link set "v$address" master lan up
  nsenter --net="$ns" sh -c "ip link set lo up && ip link set $interface up &&
    ip addr add $address/24 brd + dev $interface && ip route add default via 192.0.2.1"
}

ODP_DEMO_DIR="$demo" "$tests" --ignored --exact demo::github >/dev/null &
for device in 'd65 192.0.2.21 00:0f:d3:12:a4:7c' \
  'b10 192.0.2.34 64:16:7f:2a:9c:31' \
  'ht502 192.0.2.47 00:0b:82:5e:2a:92'; do
  read -r name address mac <<<"$device"
  host "$address" "$mac"
  ODP_DEMO_MAC="$mac" nsenter --net="$ns" "$tests" --ignored --exact "demo::$name" >/dev/null &
done
host 192.0.2.10 3c:52:82:6e:41:d7 enp3s0
computer=$ns

until [ -f "$demo/ca.pem" ]; do sleep 0.1; done
for address in 192.0.2.21 192.0.2.34 192.0.2.47; do
  until nsenter --net="$computer" bash -c "exec 3<>/dev/tcp/$address/80" 2>/dev/null; do
    sleep 0.1
  done
done

# The computer's user, alex, beside the homes that the run reads from.
mkdir "$demo/homes"
mount --rbind /home "$demo/homes"
mount -t tmpfs tmpfs /home
for home in "$demo"/homes/*/; do
  mkdir "/home/$(basename "$home")"
  mount --rbind "$home" "/home/$(basename "$home")"
done
mkdir /home/alex "$demo/shots"
cd "$demo/shots"
nsenter --net="$computer" unshare --user --map-user=1000 --map-group=1000 \
  env HOME=/home/alex USER=alex SSL_CERT_FILE="$demo/ca.pem" \
  PATH="$repo/tools/installer/target/release:$PATH" \
  vhs "$repo/docs/screenshots/installer.tape"
