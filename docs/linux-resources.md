# Phase 2c / 2d: Linux resource-group foundation and Unix runtime integration

`aer-linux-resources` provides the Linux cgroup v2 resource-group
primitive. Phase 2d wires it optionally into `aer-backend-unix` via
`UnixBackend::with_resource_group` on Linux. Capability declarations
remain unchanged (`cooperative_process_group`, no sandbox or strong
hostile-code containment claim).

## Ownership and limits

`Group` tracks ownership with an exact-once `OwnershipToken`: explicit
`Group::remove` releases ownership before returning so `Drop` never
executes a redundant or unsafe second removal. `Group::create` returns
`Result<Group, CreateError>`; if limit configuration or readback fails
after directory creation, it explicitly removes the directory and
propagates any removal failure via `CreateError::cleanup_error()` so
callers can quarantine rather than silently leaking an unmanaged group.
`Group::read_metrics()` captures `cpu.stat`, optional `memory.peak`,
`memory.events`, and `pids.events` before group removal without
fabricating missing counters as zero.

An operator supplies an absolute, exclusively delegated cgroup v2
parent below /sys/fs/cgroup, immediately above the supervisor's own
leaf, in the ordinary unified host mount layout. The parent must have
no directly attached processes, be a domain and have cpu, memory and
pids subtree controllers enabled. Refuse root, non-cgroup paths and
missing controllers. A fresh uniquely named child is created; never
adopt existing groups or edit parent limits. The path and mount must
remain stable under trusted exclusive management; path-based operations
are not an adversarial filesystem boundary.

Validated finite limits are CPU 10–64000 millicores (10 means 1% of a
core), memory 16 MiB–64 GiB aligned to the actual page size, and 1–4096
kernel tasks (threads count too). Read back cpu.max, memory.max,
memory.swap.max=0, memory.oom.group=1, pids.max and
cgroup.max.descendants=0 before issuing an attachment. Verify that the
cgroup.kill file opens. No fallback to an unconstrained group. Ancestral
limits may be tighter; these are configured maxima, not reservations.
Memory charges are cgroup-accounted, not a universal RSS or host limit.

An attachment handle writes 0 (current process) from a trusted launch
child before exec. Never attach an arbitrary PID. One handle is issued
per fresh group, and its owner must use it exactly once; kernel
migration is not subject to pids.max in the same way as fork/clone.
Future runtime integration must own that lifecycle and refuse exec on
attachment failure. No arbitrary workloads are run by the CI probes.

cgroup.kill addresses the owned group, not recycled process IDs.
Completion requires populated=0 in cgroup.events, then successful
nonrecursive removal. Root exit status and output still require the
separate supervisor. Drop only attempts removal if empty; unresolved
groups require explicit cleanup. Kernel errors remain visible.

## Native evidence gate

The Ubuntu CI step starts a transient systemd service with Delegate,
DelegateSubgroup=supervisor, a finite runtime and the ordinary runner
user. It enables controllers only within that fresh delegated subtree.
The probe is not executed as root. systemd-run uses --expand-environment=no so the service manager passes the shell program literally. Failure to obtain delegation, a
controller, or a required file fails CI rather than skipping checks.

Real probes:
- pids.max: 8-task positive control and 1-task fork denial with kernel
  pids.events counter.
- memory.max: 256 MiB positive control and 64 MiB negative control for
  a fixed touched 128 MiB allocation, verify SIGKILL plus oom_kill.
- cpu.max: 10% of one core, bounded CPU work and actual nr_throttled.
- cgroup.kill: live root/child, verify populated before kill, root
  signal, empty group after kill, and successful removal.
- Five normal unit tests cover limit ranges, units, membership parsing,
  counter validation and refusal of root/non-cgroup paths.
- Six end-to-end delegated runtime probes (`aer-cgroup-runtime-probe`)
  exercise `Runtime<UnixBackend>` with `with_resource_group`: `pids.max`
  positive/negative controls, `memory.max` positive control and SIGKILL
  OOM enforcement, `cpu.max` execution, `setsid()` session-escaping
  descendant cleanup via `cgroup.kill`, cgroup FD non-inheritance, and
  spawn-failure cgroup removal with backend reuse.

## Limitations and next gate

No claim of containment against hostile or same-UID workloads that can
change cgroup membership or resource policy; isolation from cgroup
control files, namespaces, filesystem, network, IPC and privilege
boundaries remains necessary. No disk or I/O quota. No automatic OOM
reason mapping in receipts. Pre-exec migration is not atomic birth via
clone3; trusted setup occurs before joining. Cleanup fault injection,
independent quota evidence on additional hosts, and privilege
separation are separate milestones.

Primary references:
- https://docs.kernel.org/admin-guide/cgroup-v2.html
- https://systemd.io/CGROUP_DELEGATION/
- https://www.freedesktop.org/software/systemd/man/255/systemd.resource-control.html
