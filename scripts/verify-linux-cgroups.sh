#!/usr/bin/env bash
# The only privileged operation is creating a transient systemd service.
# The probes themselves run as the ordinary runner user, never root.
set -euo pipefail
test "$(id -u)" -ne 0
cargo build --locked -p aer-linux-resources --features kernel-probe --bin aer-cgroup-probe
cargo build --locked -p aer-backend-unix --features cgroup-runtime-probe --bin aer-cgroup-runtime-probe
probe="$(realpath target/debug/aer-cgroup-probe)"
runtime_probe="$(realpath target/debug/aer-cgroup-runtime-probe)"
test -x "$probe"
test -x "$runtime_probe"
unit="aer-cgroup-probe-${GITHUB_RUN_ID:-$$}-${GITHUB_RUN_ATTEMPT:-1}.service"
sudo systemd-run --expand-environment=no --wait --pipe --collect --service-type=exec \
  --unit="$unit" \
  --property="User=$(id -un)" \
  --property="Delegate=cpu memory pids" \
  --property="DelegateSubgroup=supervisor" \
  --property="RuntimeMaxSec=120" \
  --property="KillMode=control-group" \
  /bin/bash -euo pipefail -c '
    # Explicit diagnostics for every setup guard. Do not print the host
    # environment, and do not operate on any other service or root group.
    fail() { printf "cgroup setup: %s\n" "$*" >&2; exit 1; }
    [[ "$(id -u)" != 0 ]] || fail "probe must not run as root"
    relative="$(systemctl show "$3" --property=ControlGroup --value)"
    [[ "$relative" == /*/"$3" ]] || fail "unexpected unit cgroup: $relative"
    [[ "$(systemctl show "$3" --property=Delegate --value)" == yes ]] ||
      fail "unit does not have delegation"
    parent="/sys/fs/cgroup$relative"
    membership=""
    while IFS=: read -r hierarchy controllers path; do
      if [[ "$hierarchy" == 0 && -z "$controllers" ]]; then
        membership="$path"
      fi
    done < "/proc/$$/cgroup"
    printf "delegated unit=%s membership=%s uid=%s\n" "$relative" "$membership" "$(id -u)"
    if [[ "$membership" == "$relative" ]]; then
      # Some service managers leave ExecStart in the delegated root.
      # Move only this shell, within this verified service subtree,
      # before enabling controllers. No weaker policy is permitted.
      mkdir -p "$parent/supervisor"
      printf "%s\n" "$$" > "$parent/supervisor/cgroup.procs"
    elif [[ "$membership" != "$relative/supervisor" ]]; then
      fail "unexpected supervisor membership: $membership"
    fi
    [[ -z "$(cat "$parent/cgroup.procs")" ]] ||
      fail "delegated parent still contains processes"
    printf "available controllers: %s\n" "$(cat "$parent/cgroup.controllers")"
    printf "%s\n" "+cpu +memory +pids" > "$parent/cgroup.subtree_control"
    printf "enabled controllers: %s\n" "$(cat "$parent/cgroup.subtree_control")"
    "$1" "$parent"
    exec "$2" "$parent"
  ' aer-cgroup "$probe" "$runtime_probe" "$unit"
