# Quality gates

`HTLK Quality Gate` requires success from every [CI](../.github/workflows/ci.yml)
job it depends on. Workspace and SQLite tests run alongside the Quality matrix
(static checks, lint, rustdoc and packaging). Check the failed job's summary
and logs for details. The
[library workflow](../.github/workflows/gates.yml) also runs before publication.
PR comparisons use the candidate merge against the PR base; merge queues use
the group base. Other library runs, including manual CI, compare with the first
parent. The [testing guide](testing.md) covers the feature
matrix, PostgreSQL qualification, coverage toolchains and fixture checks.

## Reproduce a candidate

Use a full checkout with the proposed merge committed at HEAD. Install Node 24,
Python 3.12, jq, ShellCheck and stable Rust. For a PR targeting `main`, run
from the repository root:

```console
base=$(git rev-parse origin/main)
python3.12 -m venv target/quality
source target/quality/bin/activate
pip install -r tools/quality/requirements.txt
bash tools/quality.sh quick "$base"
```

Use the actual base SHA for other targets. The default is `HEAD^`, which
only covers the last commit. Add new files to Git before checking them.

| `bash tools/quality.sh` command | Scope |
|---|---|
| `fmt` | Apply Rust formatting and item spacing |
| `policy "$base"` | Shared CI and release checks: policy, tooling, architecture, structure and history |
| `quick "$base"` | Check Rust formatting and spacing, then run `policy` |
| `check "$base"` | Add workflow, documentation, fixture, build, lint, license and API checks to `policy` |
| `test` | All-feature workspace and SQLite library/example tests |
| `coverage "$base"` | Stable and nightly measurements across both backends, including patch coverage |
| `mutation "$base"` | Score changed Rust source candidates |
| `all "$base"` | Run `check`, `test`, `coverage`, `mutation` and fresh package verification |

`check` also requires actionlint 1.7.12, cargo-deny, cargo-about 0.9.2,
cargo-machete 0.10.1, cargo-semver-checks 0.52.0 and nightly-2026-10-20.
For `all`, install cargo-mutants 27.1.0 and follow the [test and coverage
setup](testing.md#running-locally), including `HTLK_TEST_POSTGRES_URL`.
Coverage, mutation and `all` require a clean committed candidate. The wrapper
uses temporary reports; use the individual commands below to retain evidence.
Hosted platform, PostgreSQL version matrix, CodeQL and secret scans run in CI.

For changes under `src/` or `crates/*/src/`, set up the disposable test database
and run the primary instrumented suite from [testing](testing.md#running-locally).
Before cleaning its profiles, run:

```console
cargo +1.98.0 llvm-cov report --workspace --no-default-ignore-filename-regex --lcov --output-path target/coverage/lcov.info
node tools/quality/patch.mjs "$base" target/coverage/lcov.info
git diff "$base" HEAD -- 'crates/*/src/*.rs' 'src/*.rs' > target/quality.patch
node tools/quality/mutation.mjs target/quality.patch
```

## Interpreting failures

- Stable coverage checks lines and functions; nightly checks lines and branches.
  Each crate requires 95% lines, 95% functions and 90% branches, except
  `htlk-executable` (98%, 97%, 95% respectively) and the facade (100% for
  applicable metrics). Changed lines with LCOV counts require 95%
  coverage on PRs. The LCOV export includes `tests.rs` and `tests/` modules
  under `src/` because the patch check covers those files too. The per-crate
  thresholds use the standard JSON report. Missing file evidence fails; inspect the report for sources
  containing only declarations. Unmapped lines don't count toward the percentage.
- Mutation testing runs all-feature workspace library tests for candidates found
  in the diff. Catch at least 85% of viable mutants; timeouts and incomplete runs
  fail. CI distributes candidates round-robin, targeting 12 per job with up to
  256 jobs and eight running concurrently. It verifies each planned mutation
  appears exactly once in the results.
  The gate uses one score across all viable candidates. The local command above
  runs the same checks in one process. To reproduce a single CI job, pass its
  zero-based index and count, for example `node tools/quality/mutation.mjs shard
  target/quality.patch 0/3`. No candidates or only unbuildable mutants yield
  no score. Inspect missed mutations and test independent observable outcomes.
- [Limits](../tools/quality/policy.json) apply to Rust source trees including
  inline tests. Every function must meet the same ceilings: 10 cyclomatic,
  15 cognitive, 60 lines, 4 nesting levels and 6 arguments. Workspace duplication
  must stay at or below 3%. Unsafe keywords are prohibited.
  The checker counts conditional branches, match arms, short-circuit operators and
  `?` for cyclomatic complexity. Cognitive complexity weights control constructs
  by nesting. Length counts body token lines excluding standalone delimiters.
  Arguments include receivers.
  Duplication counts lines in both copies of exact 70-token spans, ignoring comments.
- The [repository checker](../tools/quality/repository.py) reads Cargo metadata.
  The facade depends on compiler and runtime, which independently use the
  analyzer and executable. The analyzer uses executable. Facade tests can also
  use analyzer and executable directly. Optional and renamed edges count.
  Cross-layer edges outside this graph fail, including compiler/runtime imports
  of each other.
- Tracked files must be regular UTF-8 files with portable names, LF endings,
  no trailing whitespace or conflict markers and one final newline if nonempty.
  Files over 1 MiB fail. The generated third-party notices and pinned MCP
  schema are exempt from the size and text-content checks to retain their
  exact bytes. JSON duplicate keys and invalid TOML otherwise fail.
  Ruff checks Python, ShellCheck checks shell scripts and Node parses JS modules.
- Adding Rust `allow`, `ignore` or broad suppression attributes fails the
  comparison against the base. See [exception review](../CONTRIBUTING.md#style-and-review).
  Existing exceptions remain subject to review when their code changes.
- Compare all-feature rustdoc JSON for each base crate using each revision's
  locked dependencies, so yanked historical pins remain reproducible.
  Check breaking API changes against the base, remove unused dependencies and
  reproduce default library builds on macOS and Windows. Linux checks the full
  backend matrix. Resolve secret findings and CodeQL Rust findings rated 7 or
  higher. The workflow runs Gitleaks with redaction and checks local SARIF.
- Policy comparisons reject lower floors, higher ceilings and missing limits.
  Review changes to workflow code and baselines together. Weekly Dependabot PRs
  exercise the same checks as source changes.

## Reading advisory reports

Separate absolute limits from regression checks (policy changes, API compatibility
and new exceptions). Advisory scores never override a failure in either group.

- Structure reports the count and five largest cases above each review target:
  500 file or 300 type token lines, 20 public methods per implementation target
  within a file, five explicit returns or one direct `bool` parameter. These
  are syntax counts, not resolved types or control-flow proofs. Read them
  alongside token volume, the maintainability estimate and comment lines.
- Cargo coupling counts distinct incoming and outgoing crate edges excluding
  the facade's test-only shortcuts. Instability is outgoing divided by total
  edges. Inspect heavily shared dependencies before changing a public contract.
- For each 30/90/180-day window, churn counts added and deleted lines in
  non-merge commits. Hotspots multiply per-file summed cyclomatic complexity
  and commit count, each divided by its maximum among changed, still-present
  files with positive complexity. Renames count as deletion and addition.
  Check for mechanical edits before prioritizing work.
- For performance-sensitive changes, compare [campaigns](performance.md) on
  the same hardware, backend, workload and build settings. Review variability,
  tail latency, throughput, memory and resource use. Investigate reproducible
  regressions; shared-runner timing is not a calibrated release budget.

## Repository enforcement

Once the aggregate succeeds, require it from GitHub Actions in an active `main`
ruleset with up-to-date PRs, resolved conversations, no direct pushes, deletion
or force pushes, and no routine bypass. No independent approval is required
while only one maintainer can review. Workflow YAML alone cannot enforce merges.
The [workflow tests](../tools/quality/test_workflows.py) exercise the actual
aggregate predicate with missing, replaced, failed, cancelled and skipped
results. Review workflow and checker edits together: tests in the candidate
cannot independently enforce the repository's server-side ruleset.
