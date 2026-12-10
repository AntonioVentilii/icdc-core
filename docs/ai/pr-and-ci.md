# PR & CI

Everything an agent needs to open a green PR against `icdc-core`.

This page mirrors the structure of
[`dfinity/control-panel`'s `docs/ai/pr-and-ci.md`](https://github.com/dfinity/control-panel/blob/main/docs/ai/pr-and-ci.md)
and adapts it to icdc-core's Rust-workspace + npm-script stack.

## 1. PR title: Conventional Commits

Use a [Conventional Commits](https://www.conventionalcommits.org/) title:

```
type(scope): description
type(scope)!: description   # breaking change
```

The scope is **required**: a scopeless title is rejected. Use the affected
area/crate as the scope, or a short tooling area such as `deps`.

Examples:

- `fix(settlement): safety rails (orders, trades, error shape)`
- `refactor(registry): Principal to Grantee`
- `chore(release): v0.0.7`
- `chore(npm-deps-dev): bump prettier-plugin-motoko from 0.12.5 to 0.13.0`
- `chore(github-actions): bump actions/download-artifact from 7.0.0 to 8.0.1`
- `feat(clearing)!: change settlement signature` ← `!` marks a breaking change

The `pr-title` job in `checks.yml` enforces this with the regex
`^(feat|fix|perf|deps|revert|docs|style|chore|refactor|test|build|ci)\([-a-zA-Z0-9,._/]+\)!?: .+$`
and feeds the aggregate `checks-pass` gate, so a malformed title blocks merge.

### Verbs

| verb       | when                                                     |
| ---------- | -------------------------------------------------------- |
| `feat`     | new user-visible feature or new public API surface       |
| `fix`      | bug fix                                                  |
| `refactor` | internal change with no behavior change                  |
| `perf`     | performance improvement                                  |
| `docs`     | docs only (incl. `docs/ai/**`, `README.md`, crate docs)  |
| `test`     | tests only                                               |
| `chore`    | misc maintenance (release bumps, dependency hygiene, …)  |
| `build`    | build system / packaging (`scripts/build.*`, `dfx.json`) |
| `ci`       | CI workflows / actions / `dev-tools.json`                |
| `style`    | formatting only, no logic change                         |

### Scope

Single word or comma-separated list of affected areas. Use the
existing vocabulary so it shows up grouped in changelogs.

Common scopes used in this repo:

- Crate names: `clearing`, `registry`, `minter`, `shared`
- Pseudo-areas: `ci`, `build`, `release`, `docs`, `ai`
- Dependabot-style: `npm-deps-dev`, `github-actions`, `rust`,
  `cargo-deps`

If you introduce a new scope, keep it short and lowercase, no spaces.

## 2. PR body: template

Always follow the repo's PR template. The canonical source is
[`.github/pull_request_template.md`](../../.github/pull_request_template.md).
Never invent your own structure, never drop sections, never replace
it with a free-form description. If the template changes, the new
version wins; re-read it before opening a PR.

The template mandates three sections:

```markdown
# Motivation

<!-- Why this change exists. 1-3 sentences. Link the issue / Linear /
     Slack thread if there is one. -->

# Changes

<!-- Bulleted list of what actually changed.
     Be specific about file / crate / function names where relevant.
     If you updated docs/ai/** or AGENTS.md, mention it here. -->

# Tests

<!-- What you ran locally to validate.
     Examples: `npm run test:unit`, `npm run test:integration`,
     `cargo clippy --tests -p clearing`, manual `dfx deploy --network
     local` smoke check. Screenshots only for visible UI work. -->
```

Rules:

- **All three sections are required.** Don't leave them empty, don't
  merge them, don't rename them.
- **Use the exact section headings** (`# Motivation`, `# Changes`,
  `# Tests`) so downstream tooling (release notes, search) can find
  them.
- **Do not hard-wrap lines.** Write one line per paragraph or list
  item and let the GitHub renderer wrap. Hard-wrapping at ~80 columns
  (a default many models fall back to) breaks rendering inside lists,
  blockquotes, and tables. This applies to the PR body only; source
  files still follow `rustfmt` / `prettier` / `shfmt`.
- **Atomicity statement.** If the PR touches more than one logical
  thing, add a one-liner under `# Motivation` explaining why they
  belong together. If you can't, split the PR.

## 3. Base branch & draft state

Default base branch is **`main`**. Open every PR against `main` unless
the user explicitly tells you to use a different base.

This applies **even when work is split into a wave / stack of related
PRs**. Each PR in the wave still branches from `main` and targets
`main`. Never target another open PR's branch as a base.

If a PR depends on another PR that has not landed yet:

- Mark the dependent PR as **draft** on creation.
- Note the dependency in the PR body under `# Motivation` (e.g.
  "Depends on #1234. Will mark ready once that lands.").
- Once the prerequisite merges into `main`, pull `main` into the
  dependent branch (regular merge, no force-push, see
  [§8](#8-updating-an-existing-pr)) and flip the PR to "ready for
  review".

Why this rule exists:

- One review surface per PR. Reviewers always diff against `main`.
- The prerequisite PR can be edited, force-pushed by its author, or
  re-titled without silently breaking dependents.
- `release.yml` and tag-based release flows assume `main` as the merge
  target.

**Draft state** is also the correct status for any PR that is not yet
ready for review: work-in-progress, waiting on an upstream
dependency, smoke-testing in CI. Mark it draft on creation and flip to
"ready for review" only once it stands on its own.

## 4. Atomicity

One logical change per PR. If you catch yourself writing
"and also" / "while I was there" / "I noticed that" in the body, split.

| Anti-pattern                                | Do this instead                                                        |
| ------------------------------------------- | ---------------------------------------------------------------------- |
| "Add feature X and rename old function"     | PR 1: `refactor: rename`. PR 2: `feat: X`.                             |
| "Fix bug Y and update unrelated formatting" | Two PRs.                                                               |
| "Refactor 5 modules into shared `Foo`"      | PR 1: introduce `Foo` + migrate 1 caller. PR 2..N: migrate the others. |
| "Speed up tests via CI cache + lazy WASMs"  | One PR per layer (CI infra; in-process fixture cache).                 |

This is rule 2 (scoped) of the
[code standard](./code-standard.md)
and part of the review step in
[`governance.md`](governance.md#plan-implement-review). Rule 3 of the
same standard (parallel, not stacked) is why every PR starts from
`main` ([§3](#3-base-branch--draft-state)): a PR waits for another only
when it needs the other's code.

When a wave of dependent PRs is genuinely needed, follow the base
branch + draft rule in [§3](#3-base-branch--draft-state); atomicity
and stacking are complementary, not in conflict.

## 5. Local quality gates (run before opening the PR)

From the repo root:

```bash
# 1. Format and auto-fix lint
npm run quality           # = format + lint (prettier + scripts)
npm run quality:rust      # = rustfmt + clippy --fix

# 2. Run unit tests
npm run test:unit

# 3. Run integration tests (slower; spins up PocketIC)
npm run test:integration
# Or scoped: cargo test --test it -p clearing settlement

# 4. Match CI's strict gates
RUSTFLAGS="-D warnings" cargo test --lib --bins
RUSTFLAGS="-D warnings" cargo test --test it
```

If you changed the API or a doc comment on an exposed type, regenerate
Candid as the last step before committing (it also re-runs format and
lint):

```bash
npm run did               # regenerates clearing.did, registry.did, minter.did
```

If you've never run integration tests on this machine, install
PocketIC first:

```bash
scripts/pic-install
```

## 6. CI jobs you must keep green

Defined under [`.github/workflows/`](../../.github/workflows/):

| Workflow      | Job(s)                      | What it runs                                                                                                                                                                                      |
| ------------- | --------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `checks.yml`  | `format`                    | `npm run format` on the pull request's head commit, then collects the files it changed ([below](#formatting-fixes)).                                                                              |
| `checks.yml`  | `format-apply`              | Commits those changes with the av-automation app, or fails where it can't ([below](#formatting-fixes)).                                                                                           |
| `checks.yml`  | `lint`                      | `npm run lint`: `prettier --check` + `scripts/lint.sh` (no em dash and no en dash used as a break, workspace dependencies, no generic `Result` names in `.did`, GitHub workflows, clippy, shell). |
| `checks.yml`  | `did`                       | `npm run did`, then fails on any diff in the committed `.did` files: run `npm run did` locally and commit the result.                                                                             |
| `checks.yml`  | `breaking-interface`        | On PRs only: `scripts/check.did.compat.sh` verifies each `.did` is still a Candid subtype of the base branch, unless the PR is marked breaking ([§7](#7-after-ci-fails)).                         |
| `checks.yml`  | `checks-pass`               | Aggregator gate via `.github/actions/needs_success`.                                                                                                                                              |
| `tests.yml`   | `unit`                      | `npm run build` then `npm run test:unit` (`cargo test --lib --bins`).                                                                                                                             |
| `tests.yml`   | `integration`               | `npm run build` then `npm run test:integration -- --shard N/M`: one parallel job per slice of the suite.                                                                                          |
| `tests.yml`   | `tests-pass`                | Aggregator gate via `.github/actions/needs_success`.                                                                                                                                              |
| `release.yml` | `wasm`, `candid`, `release` | Triggered by `push: tags: v*`, GitHub `release` events, or `workflow_dispatch`. Builds + uploads WASM/`*.did` artifacts and (for tags) cuts a GitHub Release.                                     |

The `Prepare` composite action (`.github/actions/prepare`) installs
the rust toolchain (`rust-toolchain.toml`), npm deps, `cargo-binstall`,
`cargo-sort`, `shfmt`, `zizmor`, and `yq`. Jobs that only build and
test pass `lint-tools: 'false'` to skip everything after the rust
toolchain. Touch [`dev-tools.json`](../../dev-tools.json) when you need
to add or upgrade one of these.

Cargo caches (`~/.cargo/registry`, `~/.cargo/git`, `target`) are keyed
on their inputs only (`Cargo.lock`, `rust-toolchain.toml`, plus the
build/download scripts for integration), never on `github.sha`, and
are saved from `main` only. Branches restore `main`'s entry; saving
per commit or per branch fills the 10 GB repo quota and evicts it.

The `tests.yml` jobs cancel a run on any branch but `main` when a newer
push to the same branch starts, so only the latest commit spends a
runner.

The `integration` job runs as a matrix of slices
(`Integration Tests (N/M)`, one per entry of its `shard` list), to cut
the wait rather than the runner minutes: each slice pays Prepare and
Build again. `scripts/test.integration.sh`
deals the tests out by name, so a new test needs no change to the
workflow. Only slice 1 saves the cache. The required check stays
`Tests Pass`, which fails if any slice fails.

### Formatting fixes

When `npm run format` changes files, the av-automation GitHub App lands them: a `🤖 Apply formatting changes` commit on a same-repo pull request (Dependabot's included), a `style(format): apply formatting changes` pull request from the `bot-format` branch when `main` drifts. Fork pull requests, the merge queue and tags can't take a commit, so there `format-apply` fails and you run `npm run format` locally. It also stops, instead of committing again, when the files still drift right after its own commit.

The landing is split in two so the bot key never sits next to repository code. The `format` job runs `npm ci` and the formatters with no secret, and [`collect-changes`](../../.github/actions/collect-changes/action.yml) uploads the changed files as an artifact. The reusable [`apply-changes.yml`](../../.github/workflows/apply-changes.yml) never checks the repository out: it validates the artifact against `paths`, mints the app token (`vars.RELEASE_BOT_APP_ID`, `secrets.RELEASE_BOT_PRIVATE_KEY`) and writes the commit through the Git Data API. A formatting change under `.github/workflows/` (the app has no `workflows` permission) or `.github/actions/` (local actions run in later jobs that hold secrets) is refused and must be committed by hand. The key is both an Actions and a Dependabot secret: Dependabot's runs only see the latter ([`release-deploy.md`](../ci-cd/release-deploy.md#secrets--variables)).

### Ratchets

The `lint` job also enforces quality gates whose thresholds are the
baseline measured when they were added. They pass today and may only
get stricter: lower a threshold (or shrink a baseline list) in the PR
that improves the code, never raise it.

| Gate                                                          | Where                                                                                                          | Baseline                                                                                                                      |
| ------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| No `unwrap`, `expect`, `panic!`, `unreachable!` outside tests | `[workspace.lints.clippy]` in `Cargo.toml`; tests allowed by `clippy.toml` and `src/clearing/tests/it/main.rs` | 8 existing sites marked `#[expect(..., reason = "baseline of the quality gate: ...")]`; remove the attribute when you fix one |
| Function length (`too_many_lines`)                            | `too-many-lines-threshold` in `clippy.toml`                                                                    | 149 lines (`add_series_impl`)                                                                                                 |
| Cognitive complexity (`cognitive_complexity`)                 | `cognitive-complexity-threshold` in `clippy.toml`                                                              | 21 (`add_series_impl`)                                                                                                        |
| Duplicated Rust code (`jscpd`)                                | `.jscpd.json`, run by `scripts/lint.duplication.sh`                                                            | 7.0% of lines (6.99% measured); list the clones with `npx jscpd --reporters console`                                          |
| Lower layers of the clearing importing `api/`                 | `scripts/lint.layering.sh`                                                                                     | 5 files in its `BASELINE`; the script fails when one is clean and still listed                                                |

## 7. After CI fails

- **`format-apply` failed** → the formatting changes could not be
  committed (fork pull request, merge queue, tag, a file under
  `.github/workflows/` or `.github/actions/`, or still drifting after
  the bot's own commit). Run `npm run format` locally and push the
  result.
- **`lint` failed** → run `npm run lint:rust` (auto-fixes clippy where
  possible). Clippy runs on every crate of the Cargo workspace, the
  three canisters and `shared`, for the wasm target, the tests, the
  examples and the benches (`scripts/lint.rust.sh`). Never silence a lint: `allow_attributes` is denied, and the
  rare justified exception is `#[expect(clippy::…, reason = "…")]`
  agreed in review. Pre-existing
  `pedantic = { level = "deny", priority = -1 }` is intentional.
- **`unit` / `integration` failed** → reproduce locally:
  ```bash
  RUSTFLAGS="-D warnings" cargo test --lib --bins
  RUSTFLAGS="-D warnings" cargo test --test it
  scripts/test.integration.sh --shard 2/4   # only the slice that failed in CI
  ```
  Don't commit `#[ignore]` to bypass: failing tests are a signal,
  not a nuisance. See [`testing.md`](testing.md) for the broader
  testing rules.
- **`breaking-interface` failed** → a canister's candid interface is no
  longer backward compatible with the base branch: a method, a field or a
  variant was removed or changed, a variant was added to a result (old
  clients cannot decode it), or a canister was removed. Interfaces are
  paired by canister name, so moving a `.did` is still checked. Reproduce locally against the branch
  you are targeting, with the `didc` version pinned in
  [`dev-tools.json`](../../dev-tools.json) on your `PATH`
  (`scripts/setup didc` installs it on Linux):

  ```bash
  scripts/check.did.compat.sh origin/main
  ```

  If the break is **unintentional**, restore compatibility (keep the old
  method or variant, add rather than change). If it is **intentional**,
  declare it with the Conventional Commits breaking-change convention;
  the job then stops requiring compatibility for the PR. It needs
  **both**:
  - a `!` before the colon in the **PR title**
    ([§1](#1-pr-title-conventional-commits)), e.g.
    `feat(clearing)!: change the settlement API`, and
  - a `BREAKING CHANGE:` footer line in the **PR body**, e.g.
    `BREAKING CHANGE: the settlement API is now incompatible`.

  Editing the title or the body does not start CI: push another commit
  or re-run the workflow so it reads them again.

## 8. Updating an existing PR

When you need to change a PR after it has been pushed (review feedback,
CI fixes, follow-up tweaks), **add new commits**. Do not rewrite history.

- **Never `git push --force` / `--force-with-lease`** on a PR branch.
- **Never `git commit --amend`** a commit that is already on the remote.
- **Never `git rebase` / squash / reword** pushed commits.
- Just `git commit` the new change and `git push`; the PR will pick it
  up.

The only exception is an **explicit user instruction** to force-push,
amend, rebase, or otherwise rewrite history (e.g. "please squash these
commits and force-push"). Without that explicit command, treat the
branch history as append-only.

## 9. CODEOWNERS auto-routing

[`.github/CODEOWNERS`](../../.github/CODEOWNERS) currently routes every
path to `@antonioventilii`. Agents do not assign reviewers; the file
does it. If/when team-based ownership is introduced (mirror
control-panel for the pattern), update this section in the same PR.

## 10. Release flow (informational)

`release-please` maintains a `chore(release): vX.Y.Z` PR from the
Conventional Commit history on `main`. Merging it creates the tag,
the GitHub Release + notes, and the `CHANGELOG.md` update; that
published Release triggers `release.yml`, which builds WASMs + Candid
for `clearing`, `registry`, `minter` (plus the downloaded `ledger` /
`index` artifacts) and attaches them via `softprops/action-gh-release`.
Deployment is separate: `main` → staging, `v*` tag → production. The
full flow, versioning rationale, and one-time setup live in
[`docs/ci-cd/release-deploy.md`](../ci-cd/release-deploy.md).

Do not edit release artifacts in tree (`*.wasm.gz`, `*.did`): they
come from the build, not from source.

## 11. Reviewing a PR

Whether you review or propose improvements, rank what you find in this
order: correctness, safety and side effects (economic safety first),
consistency with [`structure.md`](structure.md) and
[`patterns.md`](patterns.md), test coverage, maintainability,
readability. Do not suggest stylistic rewrites that improve neither
correctness nor clarity. Prefer the smallest change close to the
affected code, keep public APIs stable and backward compatible where
possible, and do not rename widely used symbols or reorganise folders
as part of an unrelated change.
