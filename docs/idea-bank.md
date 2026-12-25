# Deferred Idea Bank

> Parking lot only. Nothing here is scheduled, promised, or implemented merely because it is listed.

This file holds options that still need product evidence or design decisions.

## Promotion Rule

Start on an idea only when it has:

- a concrete user problem that the current CLI does not solve;
- a security and compatibility boundary;
- testable acceptance criteria and a place in the milestone order.

## Candidate Capabilities

### Private Team Catalog

Let a team publish an approved set of private repo tools under short names, for example `engineering/deploy-helper@v2`. This needs an ownership, authentication, and policy model before command syntax is worth fixing.

### Signed Release Policy

Verify signed tags or commits against configured trust roots. The open design work is key discovery, trust storage, rotation, and useful behavior when signatures are absent or unverifiable.

### Lazy Workspace Materialization

Fetch or materialize only the paths needed to run a tool. This should wait until the simpler identity-keyed cache is measured and its bottlenecks are understood.

### Hosted Integrations

Possible integrations include a GitHub App that reports install risk. It creates a service and trust boundary that the local CLI does not currently need.

### Broader Workspace Or Source-Control Experiments

Workspace sync, lazy repository mounts, or deeper VCS behavior may eventually grow from the cache layer. They are separate products unless the runner produces a specific need for them.

## Open Product Questions

- What useful access controls can Nodget enforce consistently across Linux, macOS, and Windows?
- Should manifests ever permit install or build steps, and how would those steps be scanned and confirmed?
- How should Nodget expose the gap between declared permissions and actual OS-level access?
- What private-repository UX works with existing credentials without Nodget collecting secrets?

## Brand Fallbacks

The working name is Nodget. Check naming and package/binary conflicts before public distribution. If a change is required, earlier alternatives were RepoX, RPX, RunRepo, GitRun, FetchRun, and RepoExec.
