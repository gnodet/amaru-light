# Distributed execution: Runtime coordinator, containers and optional Environment Workers

Status: **target architecture and migration plan**. This document describes the intended evolution of Amaru Light into Amaru Runtime. It does not claim that per-Assignment container isolation or remote Environment Worker execution is already shipped or validated.

## 1. Core model

Amaru Runtime remains the operational coordinator and the single execution control plane for one Runtime instance. It owns ticket/workflow lifecycle, scheduling, Execution and Step state, Assignment and Lease lifecycle, cancellation, retries, recovery, local state and the Runtime API/Console.

The default installation remains a single Runtime daemon with a local execution host. The local host may be embedded/in-process; operators do not need to deploy a separate Worker to use Runtime locally.

Keep these concepts separate:

- **Amaru Runtime:** the product/execution plane evolving from Amaru Light.
- **Runtime Coordinator:** the daemon/service process that owns orchestration and execution lifecycle for one Runtime instance.
- **Execution Host:** a machine/process endpoint on which an Assignment can run. Runtime has a local host and may connect to remote Environment Workers.
- **Container:** an execution strategy managed by a Host. A container is not a Host; one Host can manage many containers.
- **Environment Worker:** an optional remote Execution Host connected to one Runtime. It does not run its own scheduler, workflow engine or ticket lifecycle.
- **Agent Runtime / Agent Driver:** an agent CLI/backend such as Claude Code, Codex or OpenCode. It runs inside the execution environment; it is not the Amaru Runtime product.

## Terms used in this document

- **Assignment:** one bounded unit of work dispatched by Runtime to a Host.
- **Lease:** the time-bounded claim to execute an Assignment; expiry and fencing prevent stale attempts from committing results.
- **Fencing token:** the monotonically changing attempt/lease identity used to reject results from superseded work.
- **Execution Dispatch / Authorization Context:** Platform-managed inputs that authorize a Runtime execution; standalone mode uses Runtime-local authority instead.
- **Worker v2 AssignmentAuthorization:** the existing Platform-managed authorization contract for remote Worker Assignments.
- **Brain:** the wider Amaru product's semantic/task-intelligence service; it is not required for standalone Runtime execution.
- **Trigger:** an external or local request that asks Runtime to start work.
- **Evidence / Artifact:** durable outputs or supporting material associated with an execution.
- **Q76:** the cross-product transport decision; the selected transports are Platform-to-Runtime outbound mTLS gRPC and Runtime-to-Host WebSocket with Protobuf.
- **ADR-0112:** the cross-product capability disposition used to classify existing standalone capabilities for preservation, adaptation, replacement, deferral or removal.

## 2. Container-first execution is the default

The target Runtime runs each work Assignment in a container by default, including on its own local host. This is a deliberate migration of the current agent-turn path, not a claim that all current task execution is already containerized.

- **Podman is preferred.** It is the default provider when available and configured.
- **Docker is supported as an alternative.** Other compatible providers may be added behind the same Runtime-owned provider/strategy interface.
- Local execution and remote Environment Workers use the same container strategy contract and lifecycle semantics.
- Native-process, GUI or device access is an explicit capability exception for workloads that cannot be run appropriately in a container. It is not the default and must never be an automatic fallback when no container provider is available.
- The current agent driver starts CLI child processes through `src/process.rs`; `bot/src/runtime.rs` contains the existing Podman/Docker provider code used by the bot/container runner. Reuse or deliberately reconcile that provider code, but do not assume the whole-daemon bot container lifecycle is the same as per-Assignment container isolation. Avoid duplicating provider discovery/command handling.

The Host, not the agent, controls the provider. A workload container must never receive the host's Podman/Docker socket or unrestricted container-runtime API access. Runtime/Host owns image selection, workspace mounts, environment, resource limits, cancellation, timeout handling and cleanup. Mount only the workspace and explicitly required inputs; prevent access to unrelated host files.

A Host without a supported container provider must report that it cannot satisfy a container-required Assignment. It must not silently execute the workload as a native process.

## 3. Runtime deployment and integration modes

These are deployment/integration forms of one Runtime product, not separate Runtime products or mandatory tiers.

### Standalone Runtime

- Retains the useful standalone Amaru Light experience as selected capability by capability under ADR-0112; continuity is best-effort, not a blanket API/schema compatibility promise.
- Accepts local operator/API/Trigger requests using Runtime's local authentication, configuration and authority model.
- Uses the current local Project/workspace context, ticket intake/lifecycle, Forge/Git/PR operations, Workflows, settings, SQLite-backed state, agent sessions/drivers and Runtime Console/API as the capability inventory; each is explicitly classified preserve/adapt/replace/defer/remove under ADR-0112.
- Constructs and persists its own immutable execution snapshots from local inputs. It does not require a Platform-issued Execution Dispatch or Authorization Context.
- Runs local containerized work without Platform, Brain, a separately deployed Environment Worker or an external message broker.

### Headless Runtime

Headless means the Runtime daemon is operated without its local WebUI/Console. It does not mean Platform-managed, and it does not transfer execution ownership to Platform.

### Runtime Console

The existing WebUI remains part of the Amaru Light/Runtime repository and remains directly accessible under Runtime's own authentication and authorization rules. It is not moved into Platform.

### Platform-managed Runtime

Platform integration is optional and may be added to any supported Runtime deployment form. In this mode:

- Platform provides organizational identity, Project/Work authority, Policy/Grants, Approval records, administrative trust and fleet governance.
- Platform resolves and signs the exact authorized Execution Dispatch and bounded Authorization Context for a registered Runtime.
- Runtime validates the signed dispatch and context, pins the immutable inputs and executes it. Runtime still owns the scheduler, Execution/Step state, Assignments, Leases, Host sessions and recovery.
- Platform has its own API and frontend for enterprise/cross-Runtime management. It does not replace Runtime's API or Console.

Platform fleet management and Runtime distributed execution are different concerns:

- **Platform fleet management:** one optional Platform can govern multiple independent Runtime instances. Registering them does not merge their execution state or schedulers.
- **Runtime distributed execution:** one Runtime coordinates work across its local Host and optional remote Environment Workers.

Multiple independent Runtime instances may run without Platform. They remain isolated and separately administered; there is no implied federation or shared control plane.

## 4. When to add an Environment Worker

A Runtime may use zero, one or many Environment Workers in standalone or Platform-managed mode. Accepted ADR-0109 and ADR-0110 settle standalone trust ownership: the local operator approves enrollment, and standalone Runtime issues bounded, mode-specific Assignment authority and owns Worker authorization/revocation. Platform-managed mode retains Platform-governed administrative trust and Platform-issued dispatch authority. Q76 is closed as an architecture decision: Platform↔Runtime uses outbound mTLS gRPC and Runtime↔Host uses WebSocket + Protobuf. Exact peer authentication/bootstrap, enrollment handshake, credential lifecycle and wire-contract conformance remain implementation work and must be completed before remote Worker delivery is considered ready. Add a Worker only when a workload requires a capability unavailable on the Runtime's local machine, for example:

- another operating system or architecture;
- a GUI session or desktop application;
- dedicated hardware, GPU or device access;
- a toolchain or local service that cannot reasonably be provided on the Runtime host;
- an MCP server or other tool that must run on a particular machine.

Do not deploy a Worker merely to run another ordinary container when the local Runtime host can already satisfy the requirement.

A Worker connects outbound to its Runtime, advertises capabilities and capacity, receives bounded Assignments, acknowledges work, renews Leases, streams permitted events and logs, reports results and obeys cancellation/expiry. It has no independent scheduler, ticket state, Workflow engine, Forge lifecycle or Runtime Console.

Runtime remains authoritative for placement, Assignment creation, Lease renewal/expiry/fencing, retry/recovery, accepted result disposition and operational health. Platform may govern administrative enrollment/trust in Platform-managed mode, but it is not in the live Runtime-to-Worker dispatch path.

**Resolved authority decision:** the current Worker v2 AssignmentAuthorization remains the Platform-managed mode contract. Accepted ADR-0109/0110 add a separately discriminated standalone Runtime-local authority mode; standalone Assignments must not fabricate Platform Dispatch or Authorization Context. Runtime is the sole issuer/enforcer for standalone Assignments and binds each grant to its enrolled Worker, exact attempt, Lease/fencing token, capability/resource scope, immutable input digests and expiry. Q76 is closed as an architecture decision. The remaining work is implementation: peer authentication/bootstrap, enrollment handshake, credential issuance, rotation and revocation, and wire-contract conformance. The authoritative ADRs and cross-product reconciliation are being merged through [Amaru PR #587](https://github.com/amaru-oss/amaru/pull/587); this document must not depend on files from that unmerged branch.

## 5. Assignment and execution flow

1. A local operator/API/Trigger or, in Platform-managed mode, an authorized Platform dispatch requests an execution.
2. Runtime validates the request using the active mode's authority model and persists an immutable execution snapshot.
3. Runtime determines the required capabilities and chooses the local Host or a remote Worker authorized under the active authority mode (Platform-managed or standalone) that can satisfy them.
4. Runtime creates and persists an Assignment and Lease, binding the authority source for the active mode, before sending the Assignment to the Host.
5. The Host prepares the workspace, mounts only declared inputs, starts the configured container provider (Podman preferred), and runs the agent CLI and project checks within the bounded execution environment.
6. The Host streams permitted progress and returns a result. Runtime validates the result against the Assignment, attempt and Lease/fencing token.
7. Runtime commits the accepted state transition and local result/outbox data. In Platform-managed mode, it also sends the durable result report and Artifact/Evidence inputs to Platform for idempotent capture.
8. Runtime owns cancellation, retry/recovery and cleanup. A Host restart or Lease expiry must not allow stale work to overwrite a newer attempt; orphaned containers must be cleaned up.

The same Assignment and container-strategy semantics apply to local and remote Hosts. Platform-managed result/Evidence handoff is an integration mode; standalone Runtime retains its local result and artifact behavior without a Platform receipt.

## 6. Workspace, secrets and isolation

- Preserve workspace identity and Host affinity across an Assignment and its retries. The distributed model must account for uncommitted and untracked workspace state where the current Light lifecycle requires it.
- Deliver only the inputs, credentials and secrets required for the specific Assignment/Step/Lease. Never place secret values in ordinary Events, logs, result reports or Artifacts.
- Do not mount the Podman/Docker socket into workload containers.
- Do not expose host files outside explicit workspace/input mounts.
- Apply bounded resource limits and reliable cancellation/timeout/crash cleanup.
- A remote Worker is not trusted merely because it connected; enrollment, machine identity, revocation and Assignment authorization must be explicit.

## 7. Migration path

1. Map every current host-side operation (worktree/mirror, agent process, checks, Forge/Git, credentials, setup/install and cleanup) to Runtime coordinator or Execution Host ownership.
2. Preserve the current local container path and reconcile `bot/` as the existing container runner.
3. Introduce one Runtime-owned container provider/strategy interface with Podman preferred and Docker supported.
4. Route local work through the same Assignment/Lease lifecycle intended for remote execution, using the embedded/local Host first.
5. Add remote Environment Workers only after the protocol, identity, Assignment, Lease, workspace and recovery contracts are validated.
6. Add Platform-managed enrollment, signed dispatch and result/Evidence handoff as optional cross-product integration; do not make them prerequisites for standalone Runtime.

## 8. Current implementation status and non-goals

Cross-product ownership and ADR disposition are being reconciled in [Amaru PR #587](https://github.com/amaru-oss/amaru/pull/587). That PR is not yet merged; until it lands, this document intentionally links only to the PR and does not rely on files from its working branch. The merged ecosystem documentation will be the source of truth for cross-product ownership and sequencing.

The current Amaru Light repository contains the local daemon, whose agent driver currently spawns CLI child processes through `src/process.rs`, and Podman/Docker provider code in `bot/src/runtime.rs` used by the bot/container runner. Per-Assignment container execution is a target migration. The distributed Execution Host/Worker architecture is tracked by [Epic #270](https://github.com/amaru-oss/amaru-light/issues/270); the container strategy work is tracked by [#331](https://github.com/amaru-oss/amaru-light/issues/331), and Runtime deployment modes by [#432](https://github.com/amaru-oss/amaru-light/issues/432). The remote Worker protocol, trust bootstrap and distributed recovery must not be described as shipped until implementation and conformance evidence exist.

This target does not introduce multi-tenancy/RBAC into standalone Runtime, make Platform mandatory, require a Worker for ordinary work, mandate an external broker, move Runtime Console into Platform, or replace the Web UI with a desktop/Tauri client. SQLite remains the existing standalone persistence path; PostgreSQL is a possible optional Runtime backend in the wider target architecture, not a claim about current Amaru Light support.
