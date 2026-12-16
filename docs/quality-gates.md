# Quality gates

`HTLK Quality Gate` requires success from all six [CI](../.github/workflows/ci.yml)
jobs it depends on. Check the failed job's summary and logs for details. The
[library workflow](../.github/workflows/gates.yml) also runs before publication.
PR comparisons use the candidate merge against the PR base; other library runs
compare with the first parent. The [testing guide](testing.md) covers the feature
matrix, PostgreSQL qualification, coverage toolchains and fixture checks.

## Reproduce a candidate

Use a full checkout with the proposed merge committed at HEAD. Install Node 24,
Python 3.12, stable Rust, cargo-machete 0.10.1, cargo-semver-checks 0.52.0 and
cargo-mutants 27.1.0. From the repository root:

```console
base=$(git rev-parse origin/main)
python3 -m venv target/quality
source target/quality/bin/activate
pip install -r tools/quality/requirements.txt
python -m unittest discover tools/quality
python tools/quality/structure.py "$base"
node --test tools/quality/*.test.mjs
node tools/quality/history.mjs
cargo machete
cargo semver-checks --workspace --all-features --baseline-rev "$base"
```

For changes under `src/` or `crates/*/src/`, set up the disposable test database
and run the primary instrumented suite from [testing](testing.md#running-locally).
Before cleaning its profiles, run:

```console
cargo +1.98.0 llvm-cov report --workspace --lcov --output-path target/coverage/lcov.info
node tools/quality/patch.mjs "$base" target/coverage/lcov.info
git diff "$base" HEAD -- 'crates/*/src/*.rs' 'src/*.rs' > target/quality.patch
node tools/quality/mutation.mjs target/quality.patch
```

## Interpreting failures

- Stable coverage checks lines, functions and missed-line budgets; nightly checks
  lines and branches. The runtime's original advisory allowance predated the current
  suite. Runs on main and a dependency PR missed 3,641 and 3,637 lines respectively;
  the enforced allowance is 3,650. Changed lines with LCOV counts require 95%
  coverage on PRs. Missing file evidence fails; inspect the report for sources
  containing only declarations. Unmapped lines don't count toward the percentage.
- Mutation testing runs all-feature workspace library tests for candidates found
  in the diff. Catch at least 80% of viable mutants; timeouts and incomplete runs
  fail. No candidates or only unbuildable mutants yield no score. Inspect missed
  mutations and test independent observable outcomes.
- [Limits](../tools/quality/policy.json) apply to Rust source trees including
  inline tests. Existing violations may not grow. The previous tree is measured
  afresh, so improvements above the limit become the next ceiling. Renamed or
  moved functions are new. Split complex decisions into cohesive helpers.
  The checker counts conditional branches, match arms, short-circuit operators and
  `?` for cyclomatic complexity. Cognitive complexity weights control constructs
  by nesting. Length counts body token lines excluding standalone delimiters.
  Arguments include receivers. Unsafe keywords are counted per file.
  Duplication counts lines in both copies of exact 70-token spans, ignoring comments.
- Token vocabulary volume, the derived maintainability estimate, comment lines,
  and 30/90-day churn are diagnostic. They do not determine merge eligibility.
- Check breaking API changes against the base, remove unused dependencies and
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
