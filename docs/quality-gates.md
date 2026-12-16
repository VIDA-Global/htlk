# Quality gates

`HTLK Quality Gate` requires success from all six [CI](../.github/workflows/ci.yml)
jobs it depends on. Check the failed job's summary and logs for details. The
[library workflow](../.github/workflows/gates.yml) also runs before publication.
PR comparisons use the candidate merge against the PR base; other library runs
compare with the first parent. The [testing guide](testing.md) covers the feature
matrix, PostgreSQL qualification, coverage toolchains and fixture checks.

## Reproduce a candidate

Use a full checkout with the proposed merge committed at HEAD. Install Node 24,
Python 3.12, jq, stable Rust, cargo-machete 0.10.1, cargo-semver-checks 0.52.0 and
cargo-mutants 27.1.0. From the repository root:

```console
base=$(git rev-parse origin/main)
python3 -m venv target/quality
source target/quality/bin/activate
pip install -r tools/quality/requirements.txt
python -m unittest discover tools/quality
python tools/quality/structure.py
node --test tools/quality/*.test.mjs
node tools/quality/history.mjs
cargo machete
rustup toolchain install nightly-2026-10-20 --profile minimal
bash tools/quality/compatibility.sh "$base"
```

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
  fail. CI distributes the full candidate list round-robin across up to 256 jobs
  and verifies each planned mutation appears exactly once in the results.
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
- Token vocabulary volume, the derived maintainability estimate, comment lines,
  and 30/90-day churn are diagnostic. They do not determine merge eligibility.
- Compare all-feature rustdoc JSON for each base crate using each revision's
  locked dependencies, so yanked historical pins remain reproducible.
  Check breaking API changes against the base, remove unused dependencies and
  reproduce default library builds on macOS and Windows. Linux checks the full
  backend matrix. Resolve secret findings and CodeQL Rust findings rated 7 or
  higher. The workflow runs Gitleaks with redaction and checks local SARIF.
- Policy comparisons reject lower floors, higher ceilings and missing limits.
  Review changes to workflow code and baselines together. Weekly Dependabot PRs
  exercise the same checks as source changes.

## Repository enforcement

Once the aggregate succeeds, require it from GitHub Actions in an active `main`
ruleset with up-to-date PRs, resolved conversations, no direct pushes, deletion
or force pushes, and no routine bypass. No independent approval is required
while only one maintainer can review. Workflow YAML alone cannot enforce merges.
