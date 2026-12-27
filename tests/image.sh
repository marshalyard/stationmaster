#!/usr/bin/env bash
# Checks the container image: builds it, unless one is named, and uses it as the README says.
set -euo pipefail

cd "$(dirname "$0")/.."
image=${1:-}
if [ -z "$image" ]; then
  image=stationmaster:test
  docker build -q -t "$image" . >/dev/null
fi

name=stationmaster-test-$$
work=$(mktemp -d)
cleanup() {
  docker rm -f "$name" >/dev/null 2>&1 || true
  docker volume rm "$name" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

fail() {
  echo "FAIL: $1" >&2
  docker logs "$name" >&2 2>&1 || true
  exit 1
}

echo '{}' >"$work/config.yaml"
cp examples/shop.yaml "$work/"
chmod 755 "$work"
chmod 644 "$work"/*
limits=(-v "$work:/etc/stationmaster:ro" -v "$name:/var/lib/stationmaster" --read-only --cap-drop ALL)

# A command in a container of its own.
once() { docker run --rm "${limits[@]}" "$image" "$@"; }
# A command that asks the one that runs.
ask() {
  docker run --rm "${limits[@]}" --network "container:$name" \
    -e STATIONMASTER_ACCOUNT=stationmaster::account/ops \
    -e STATIONMASTER_KEY=/var/lib/stationmaster/ops.key "$image" "$@"
}

start() {
  docker run -d --name "$name" -p 127.0.0.1::8060 "${limits[@]}" "$image" >/dev/null
  url=http://$(docker port "$name" 8060/tcp | head -1)
  for _ in $(seq 100); do
    curl -sf "$url/readyz" >/dev/null 2>&1 && return
    sleep 0.2
  done
  fail "never became ready"
}

stop() {
  docker stop -t 30 "$name" >/dev/null
  code=$(docker inspect -f '{{.State.ExitCode}}' "$name")
  [ "$code" = 0 ] || fail "exited with $code when stopped"
  docker rm "$name" >/dev/null
}

explains() {
  said=$(ask explain --as mira --tenant shop roundhouse:CallFunction "function/$1")
  [ "$said" = "$2" ] || fail "function/$1: $said"
}

user=$(docker inspect -f '{{.Config.User}}' "$image")
case "$user" in "" | 0 | 0:* | root*) fail "runs as root" ;; esac

key=$(once key /var/lib/stationmaster/ops.key)
once operator add /etc/stationmaster/config.yaml ops "$key" >/dev/null
start
ask apply -f /etc/stationmaster/shop.yaml >/dev/null
rule=stationmaster:shop:policy/run-orders
explains orders-new "allowed by $rule, statement 1"
explains orders-refund "denied by $rule, statement 2"
[ "$(curl -s -o /dev/null -w '%{http_code}' "$url/v1/user")" = 401 ] || fail "answers strangers"
stop

# Everything is on the volume.
start
explains orders-refund "denied by $rule, statement 2"
stop

size=$(docker image inspect -f '{{.Size}}' "$image")
echo "OK: $image, $((size / 1000000)) MB, user $user"
