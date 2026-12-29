#!/usr/bin/env bash
# The only privileged operation is creating a transient systemd service.
# The probe itself runs as the ordinary runner user, never root.
set -euo pipefail
test "$(id -u)" -ne 0
cargo build --locked -p aer-linux-resources --features kernel-probe --bin aer-cgroup-probe
probe="$(realpath target/debug/aer-cgroup-probe)"
test -x "$probe"
sudo systemd-run --wait --pipe --collect --service-type=exec \
  --unit="aer-cgroup-probe-${GITHUB_RUN_ID:-$$}-${GITHUB_RUN_ATTEMPT:-1}" \
  --property="User=$(id -un)" \
  --property="Delegate=cpu memory pids" \
  --property="DelegateSubgroup=supervisor" \
  --property="RuntimeMaxSec=90" \
  --property="KillMode=control-group" \
  /bin/bash -euo pipefail -c '
    test "$(id -u)" -ne 0
    membership="$(awk -F: '"'"'$1 == "0" && $2 == "" {print $3}'"'"' /proc/self/cgroup)"
    [[ "$membership" == */supervisor ]]
    parent="/sys/fs/cgroup${membership%/supervisor}"
    [[ "$parent" != /sys/fs/cgroup ]]
    test -z "$(cat "$parent/cgroup.procs")"
    printf "%s\n" "+cpu +memory +pids" > "$parent/cgroup.subtree_control"
    exec "$1" "$parent"
  ' aer-cgroup "$probe"
