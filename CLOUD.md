# Development in Codex Cloud

Use Cloud for code changes, reviews, documentation, decision tests, and Linux tests.
Keep the live supervisor on the machine it watches. Run the final macOS checks on a Mac.

## Project context

1. Read [AGENTS.md](AGENTS.md) for the rules and command limits.
2. Read [README.md](README.md) for behavior, platforms, settings, and the current roadmap.
3. Read [PORTING.md](PORTING.md) for the decision vectors, schemas, and contracts.
4. Ask the owner to select the next feature. The roadmap does not authorize all its work at once.

Multiple GitHub pools, general `command`/`static` adapters, and read-only fleet collection/placement are implemented.
`mm metrics` exports cached machine/resource readings in Prometheus format (METRICS.md).
`mm serve` provides loopback HTTP hosting; Prometheus configuration and systemd/launchd collection/hosting templates
are in MONITORING.md. Live service managers, private peer hosting and production integrations still require the
owner's target machines. Grafana fleet/resource dashboards and Prometheus alert rules/provisioning are in
GRAFANA.md; real dashboard rendering and notification delivery need owner acceptance. Scope 1's pure shared storage
model, schema, limits and mount-selection contract are in STORAGE.md. Scope 2 adds opt-in Linux discovery/capacity
through `mm storage`, with bounded owned workers and no runtime cache/supervisor changes or new metrics. Scope 3 adds
Mac discovery/capacity and proven APFS shared-container identities through the same command, preserving Linux
collection. `mm storage io --interval SEC` adds bounded Linux sysfs/Mac IOKit device counters and rates in a separate
standalone schema. Fleet storage export is opt-in: `mm storage record` (its own timer, never the supervisor) writes
`storage.json`, `mm serve` adds `/storage.json`, `[[machines]].storage_url` lets `mm collect` cache peers under
`fleet-storage/`, and `mm metrics` exports `machine_manager_storage_*` families; the Storage dashboard and storage
alerts are in GRAFANA.md.
See STORAGE.md for target checks.
Tailscale is the preferred private transport; TAILSCALE.md documents the opt-in `mm tailscale` SSH helper and
per-peer service templates. Cloud fixtures do not authorize a tailnet login, policy changes or persistent tunnels.
Use the README roadmap as the source when its details change.

## Tools

Use the Rust toolchain that `rust/rust-toolchain.toml` pins (rustup installs it).
Ensure `git`, `ps`, and `lsof` are available. On Ubuntu, `procps` provides `ps`.
Some tests use `/usr/bin/git`; check that path during setup.
No project service must run before the tests.

## Setup request

Paste this request into the Cloud environment setup chat:

```text
Prepare this repository for Linux development.
Read AGENTS.md, CLOUD.md, README.md, and PORTING.md.
Use the pinned Rust toolchain. Ensure git, ps, and lsof are available.
Check that /usr/bin/git exists.
Use the existing test fixtures and temporary data folders.
Do not copy a live machine profile, credentials, queue, or runtime data.
Do not install or start machine-manager as a persistent service.
Run these commands from the repository root:
  cd rust && cargo test --locked --workspace
  cd rust && cargo test --locked -p mm-conformance --test vectors
Record the commit, toolchain version, platform, commands, exit codes, and summaries.
List skipped tests and their reasons from tests/results/.
Report failures. Keep all safety guards and test assertions in place.
Report the Mac checks that still remain.
```

The tests use temporary `HOME`, `MM_BASE`, and `MM_DATA` folders.
Test service commands use fixtures. They do not authorize commands against a real install.
The suite writes one report per group in `tests/results/`. Git ignores these reports.
Copy useful reports into the task result before its saved state expires.

## GitHub Actions

The `Tests` workflow runs the full suite and decision vectors for every pull request
and push to `main`, on Ubuntu 24.04 and macOS 15 with the pinned Rust toolchain.
Each matrix job runs independently, reports failures and skip reasons in its job summary,
and uploads `tests/results/` as an artifact for 14 days, including on test failure.
The workflow uses the test fixtures and does not install a persistent supervisor.
A separate Linux job downloads checksum-pinned Prometheus 3.15.1, checks the scrape configuration, and runs
`tests/check_prometheus.py` against disposable loopback endpoints and a temporary TSDB. It verifies ingestion,
peer metrics, staleness and endpoint failure, and uploads its report for 14 days. Nothing is installed as a service.

The Prometheus integration also runs the alert-rule fixtures (thresholds, pending/firing/recovery, stale/outage
suppression and resource identity/unit matching), evaluates a real alert, and executes every Grafana panel query.
A separate Grafana integration job uses a digest-pinned official Grafana 13.3.0 image, a random temporary admin
password and read-only provisioning. It verifies health, anonymous API rejection, the datasource UID and both
dashboards via the Grafana API, then removes its container/data. It does not check browser rendering or send
notifications. Grafana/Docker are not required for the normal Rust suite.

These hosted runner checks cover platform compatibility. Real systemd user service
recovery and collection/placement between the owner's machines still need target-host
validation before deployment.
Hosted macOS kernels may omit compressor segment sysctls. The live suite reports that
capability check as a skip only when `sysctl` confirms an unknown key; the remaining
readings still run. The supervisor keeps missing readings unknown and retains its guards.

## Owner steps

1. Commit and push these instructions before Cloud needs to read them from GitHub.
2. In Codex, select **Work in > Cloud > Select environment > Create environment**.
3. Select this GitHub repository. Complete any required account connection.
4. Select **Get started**, then paste the setup request above.
5. Review failures, skipped tests, installed tools, and access settings.
6. Resolve setup failures, save the setup, then select **Publish**.
7. After **Environment published** appears, select **Start a new task**.
8. Ask the first task to confirm its commit and repeat both test commands.

These steps follow the [official Cloud environment guide](https://learn.chatgpt.com/docs/environments/cloud-environments).
Publish captures the prepared setup. A new task has its own working files.
Keep source changes in Git branches and pull requests.
Local personal skills and private project notes need separate preparation if a task requires them.

## Checks that need a Mac

Linux skips tests that need real macOS readings or services.
Some optional checks also skip when their required inputs are absent.
Report these skips. A Linux pass does not prove that the Mac checks passed.

1. Check out the proposed change in an isolated Mac worktree.
2. Ask the installed `mm` where tests can run. Follow its placement result.
3. Run the full test suite and vectors on the Mac.
4. Check the live readings, power readings, and service behavior relevant to the change.
5. Report test results and any checks that did not run.
6. Use a separate owner-authorized procedure to update the live service.

Keep the installed profile, settings, queue, and runtime data in place.
Do not clear safe mode or restart the live supervisor as part of Cloud setup.
