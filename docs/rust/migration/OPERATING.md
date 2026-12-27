# Network operations

[AGENTS.md](../../../AGENTS.md) is the startup guide. Apply the current user's instructions first. Use the sections below when their conditions apply. Keep historical paths, model selections and delivery records as evidence of their own runs.

## Resume an interrupted batch

1. Locate the real checkout. A T3 scratch directory can contain proposals and a local checkpoint while the configured checkout is elsewhere. Confirm the Git root, branch, revision, worktrees, active sessions, reservations and native processes. Treat a stale PID or marker as a reason to check ownership.
2. Reconcile the latest local source manifest with the working files, including untracked paths. Check the last result or interruption and any pending review. Keep private receipts out of Git. Recover drift before replaying a script or applying older proposals. Never replace a dirty base with HEAD.
3. For this migration, read only the relevant system rows of [the inventory](../net-migration-status.json) and the [dependency map](../net-migration-plan.md). On branches with the Network CI driver, `tools/ci/network-focus.json` selects its focused programs. Implementation assignments follow the user's scope.
4. The lead checks the usage reserve once on resume, before dispatching substantial work and at handoff. Use `cx limits` where available. Account for cache age and in-flight work. Check more frequently near the reserve and pause early if the margin is uncertain. Workers share the lead's stop decision.

### Branches and recovery

Keep `main` as the baseline and `rust/network-ci-integration-20261117` as the single long-lived migration branch. Base temporary `worker/<system>-<task>` branches on an agreed integration commit. Record the base, tip, paths and validation state in the handoff. Integrate reviewed work on the migration branch and keep unfinished work recoverable.

Before retiring a worker branch, check its owner, workspace, open pull requests and exact remote tip. Verify that tip is incorporated or preserve it under `archive/YYYY-MM-DD/<original-branch>` and read the tag back from the remote. Delete only the recorded tip with an explicit lease. If the branch moved, review the new work first. See the [archive inventory and recovery commands](BRANCH-ARCHIVE.md).

## Short commands from the checkout

Run `python -B tools/rustium.py resume` once to compare Git, the net and AGENTS.md working files and saved build markers against `.scratch/rustium/checkpoint.json`. With a checkpoint, exit 0 means a match, 1 means drift and 2 means verification failed. Without one, the command reports the checkout for manual reconciliation. Check staged changes, native processes, GN arguments and the lock separately. Use the [CLI guide](WORKFLOW.md) for handoff, parity, planning and diagnostics.

Use `--checkpoint PATH` for a different receipt. At handoff, keep a verified current copy in the ignored local path. Preserve older receipts separately. Never refresh hashes to dismiss unexplained drift.

Use `python -B tools/rustium_brief.py --system list` for component names. Use `python -B tools/rustium.py inspect quic dns` for focused briefs. Treat inventory assignments as historical. Give each worker its own paths, base, interface decisions and outstanding failures.

## Dispatch

Use one lead. Check other active sessions before allocating workers. Require a disjoint path assignment, an exact base and a named owner for every shared interface. The lead controls shared GN and toolchains, shared Rust exports and bridges, IPC and task/thread contracts, shared http_util.cc edits, the benchmark gallery and configured-tree writes. Agree on interfaces for cyclic dependencies before parallel edits. Keep non-Network work on hold except for recorded dependencies.

- **With a repository coordinator**, run its check and status commands once. Use its director lease, queue, ownership map, worker reservations and job gate. Only the lead writes coordination state. Recover an interrupted lease using evidence of session, process, worktree and job state. Never steal one by age.
- **Without the coordinator**, use one local ownership record for the batch. Record owner, system, exact paths, base, state and handoff. Reuse an existing intake record if present. Resolve conflicting owners before dispatch. A missing helper alone does not require searching other repositories or recreating a service. This fallback does not replace the laptop's native lock.
- **Workers** use an isolated task checkout when available or an exclusive proposal directory with hash-bound inputs. Check existing workspaces and space first. Keep at most eight worker workspaces plus necessary review space. Avoid full copies, worker gclient sync and writes to configured sources or nested dependency repositories. Never delete a dirty, live or unreviewed workspace.
- **Handoff** consists of the exact task commit or a changed-path manifest with before and after hashes, decisions affecting observable behavior, review needs, tests prepared or executed, and remaining provider or platform work. Keep at most eight deliveries awaiting validation. Consolidate repairs when the queue is full.

When a repository coordinator is available, retain its lifecycle and evidence schema. Confirm submitted commits are in scope and the worker has finished with a clean tree. Store durable evidence in the component archive or `docs/rust/migration/evidence/`. Leave local machine receipts private. Release the worker slot on submission and track pending validation separately. Keep unintegrated task branches and all live, dirty or unreviewed workspaces.

## Combine and validate

The lead checks every submitted path for overlap and drift, reviews the diff against the frozen C++ and helper closure, and assembles one coherent batch. Collect final manifests once per delivery. Skip unchanged proposals and avoid replaying old overlays. Reuse shared Rust types and generated-header contracts. Verify GN source membership, CXX declaration and implementation placement, removed fields in test peers, and ordinary call sites. Run independent review where required. Keep every failure visible.

On the laptop, serialize native work and source installation through the existing native gate. Check live compiler and test processes as well. If a job is active, leave its files and Git identity untouched. Recheck hashes under the lock before installation. Never resume an archived desktop build. Use the existing compatible output for local feedback. Check the exact arguments, dependency database, build log, toolchain and generated link pool. Preserve separate QUIC and reference configurations.

When execution is due, deduplicate targets by configuration, refresh a stale graph once, and issue one incremental build per compatible group. Capture independent diagnostics in that invocation. Preserve raw logs and exit codes. Where available, use `cx log FILE OFFSET` with the previous byte offset for new diagnostics. Inspect full failures when needed. Route the first actionable error to its owner. Combine repairs, then run the failing case first and the full applicable suites. Keep source and toolchain identity stable through execution. Capture process exit, actual cases, skipped and failed tests, smoke results and remaining platform obligations. A partial build or source check cannot establish a passing suite.

## Delivery and evidence

Use the [PR handoff](CI-RUNNER.md#worker-handoff-and-ci-feedback) for reviewed commits. The standing scoped push authorization covers intended task and integration branches of manvankaliber/Rustium. The lead assigns a push owner and coordinates the Network PR. Exclude credentials, local receipts and unrelated drafts. Preserve the user's limits on external actions.

Keep the acceptance ledgers and independent reference evidence. Track C++ logic, Rust ownership behind bridges, configured validation, production integration and eventual retirement separately. Include ABI, supported platforms, sandbox boundaries and callback behavior in review. Keep unsafe code narrow and document its safety conditions. Treat forwarders and C++ delegation as outstanding implementation work. Require passing tests and accepted independent review for merge readiness. Deferred checks stay open and preclude full acceptance. Windows results apply to the tested configuration only.

Consult the [benchmark policy](benchmark-policy.md) before any measurement, import, export or site work. If the policy is unavailable, leave that work pending. Keep timing quiet, freeze inputs without mutable hard links, archive every run and regression with provenance, preserve batch membership and uncertainty, and retain optimization follow-ups. Hold publication and synchronize the offline gallery and dashboard only after accepted canonical imports.

At a handoff or stop, save one compact checkpoint with the source identity, state of each system, outstanding native work, validation state, last actionable failure and next step. Keep exact logs in files. Update the record when ownership, risk or validation changes.
