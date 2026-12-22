# Rules for everyone working in this repository

Read this first. It applies to people and to coding agents alike.

## What this project is

A registration site for a running event, written from scratch in Rust for a university networking
course. The owner must be able to explain every line at an oral defence, so clarity beats cleverness.
Beyond the assignment, the aim is to serve as many visitors as possible with as little memory, CPU
and bandwidth as possible, and to prove every claim with a measurement.

## Hard rules

1. **No external Rust dependencies.** `Cargo.toml` has an empty `[dependencies]` and stays that way.
   If something is missing from `std`, write it (see `src/crypto.rs`) or call the operating system
   through hand-written `extern "C"` declarations.
2. **Language.** Code, identifiers, comments, commit messages, issues and pull requests are in
   English. Text shown to a visitor is in Serbian (Latin script) and lives in the front end
   (`static/`, joined at build time into one document) and in `src/receipt.rs`, nowhere else. The API speaks in codes
   (`"error":"full"`), never in sentences.
3. **One build at a time.** Never run `cargo` directly. Use `./scripts/dev.sh` (`build`, `test`,
   `e2e`, `check`, `shot`, `front`). It holds a machine-wide lock, so builds and headless browsers never
   run in parallel, and it keeps each worktree's build output apart. If it waits, someone
   else is building; do not work around it. Several concurrent builds can exhaust the laptop's memory.
4. **Do not benchmark on your own.** Throughput numbers taken while other work runs on the same
   laptop are meaningless. Report deterministic numbers (bytes, allocations, system calls, lines)
   and leave req/s measurements to the maintainer, who runs them one at a time.
5. **Privacy.** JMBG and e-mail never appear in the public state, in logs, or in URLs. All data in
   the repository is synthetic; never commit real personal data.
6. **No heavy tools without need.** Do not start Chromium unless the task is about the front end,
   and then only through `./scripts/dev.sh shot` or `./scripts/dev.sh front`.

## Style

- Comments explain *why* and what a reader cannot see from the code. A newcomer to Rust and to
  networking should be able to follow a file from top to bottom.
- Prefer a few plain lines to an abstraction. No macros, no generics beyond what `std` forces.
- `unwrap()` only where failure is impossible, with a comment saying why. A bad client must never
  take a worker or the server down.
- Every user-visible behaviour is covered by a check in `test/e2e.py`; pure logic has unit tests
  next to the code.
- Keep the front end one HTML document with no framework and no web fonts. Its source lives in
  `static/` as small modules that `build.rs` joins into that one document (`docs/FRONTEND.md`).
  Its transfer size is a feature: measure it before and after (`./scripts/dev.sh size`).
  `./scripts/dev.sh size` (also the last step of `check`) fails when the page is over its ceiling in
  `docs/budgets.tsv` or in `test/size.py`; a pull request that shrinks the page lowers the ceiling,
  one that grows it raises the ceiling and says how many bytes it added and why. The first TCP
  flight is 14,480 B: the gzip page (headers included) fitted in it until the account and VIP views
  of the assignment were added, which the owner accepted; `size` prints how far over it is, and
  getting back under that line is worth more than any other saving on the page.

## Working on an issue

1. Work in your own git worktree and on a branch named `issue-<number>-<short-name>`.
2. Do exactly what the issue says. If the issue is wrong or incomplete, say so in a comment on the
   issue and stop, rather than guessing.
3. Before you open a pull request: `./scripts/dev.sh check` must pass (it includes the footprint
   budget, `scripts/footprint.budget`; a pull request that changes a limit says why), new
   behaviour must have a test, and `README.md` / `docs/` must match the code.
4. One issue, one pull request, with `Closes #<number>` in the description. Describe what changed,
   why, and how you verified it, with before/after numbers where the issue asks for them.
5. Do not write `@name` anywhere on GitHub; it notifies people.

## Useful facts

- The server listens on `ADDR` (default `127.0.0.1:7878`) and keeps its files in `DATA` (default
  `data`). Tests use a free port and a temporary data folder; do the same for experiments.
- `docs/BASELINE.md` holds the measured starting point. `docs/PLANNING.md` holds the target design
  and the split of the roadmap into topics.
