# Rune: the desktop window's UI framework

Read on 2026-12-16 from <https://github.com/anomalyco/rune> (repository home
and README, default branch `dev`); nothing was installed or run.

Owner's ask: "ileride arayüz, UI geliştirebiliriz şunu kullanarak:
https://github.com/anomalyco/rune". This note records what Rune is and what
adopting it for an onerig UI would cost. The window built on it is in
`../desktop/design_draft.md`; the sections below are the notes as they were
taken, corrected at the end.

## What it is

- Rune ("Native UI framework", anomalyco, MIT) is a native GPU-rendered Rust
  UI framework for macOS, Windows, Linux, iOS, Android and the web, with its
  own renderer, text stack, layout and springs.
- It is pre-release: depend on it by pinning a `dev` git revision (`dev` is
  never rewritten). A consumer must repeat Rune's four workspace
  `[patch.crates-io]` entries (`winit`, `parley_engine`, `wgpu-hal`, `naga`)
  at the same revision in its workspace root; its other forks are path
  dependencies inside the checkout. Development snapshots are also published
  to crates.io as `rune-ui` `0.0.0-dev.N` plus companion crates.
- Headless by design: an app can render to PNG, dump its element tree and be
  driven with scripted input, so an agent can check its own work.
- `rune-cli` (installed from the git rev) provides `rune new`, `rune dev`,
  `rune check`, `rune doctor` and `rune bundle`, which builds signed desktop
  packages without Bash or Python.
- Windows uses the MSVC toolchain by default; the GNU toolchain additionally
  needs MinGW-w64's binutils (`dlltool`) on `PATH` (rust-lang/rust#140704).
- The project does not take pull requests; issues are opened by agents on the
  owner's behalf.

## Fit for onerig

- onerig's non-goals keep the binary free of a GUI (no Electron GUI, embedded
  browser, mobile companion or cloud relay), so a Rune UI would be a separate
  package/binary beside `onerig`, much like `onerig-gateway` or the VS Code
  extension idea (step 55), not a change inside the core binary.
- The headless PNG/element-tree rendering and scripted input fit onerig's
  habit of testing rendered output; `rune bundle` would complement per-OS CI
  release packages and notes (step 61).
- Costs and risks: a pre-release pinned git dependency plus four workspace
  patches that every bump must keep in step; per-OS build toolchains,
  signing and packaging; and a large visual rewrite. No brief or design has
  been written and no decision to build one has been made.

## Read again on 2026-12-23

At `dev` `080b6271e3f0` (2026-12-22):

- The four `[patch.crates-io]` entries are no longer needed. A consumer only
  pins the git revision (the supported way) or a `rune-ui` `0.0.0-dev.N`
  snapshot from crates.io.
- The MSVC toolchain is enough on Windows. `examples/hello` is the smallest
  start.
- A crate with a git dependency cannot be published to crates.io, and inside
  the workspace CI would build `wgpu` on three systems. So the UI would be a
  package outside the workspace, reading the same JSON the web page reads
  (`/events`, `/diff`, `/settings`, `/image`, `/send`).

Owner's order, 2026-12-23: the web page grows first, then Rune.

## Built on it, 2026-12-23

What the first window (step 60) showed, at the same revision, on Windows:

- `rune-ui` is not on crates.io: its index answers 404. The git revision is the
  only way in.
- It needs Rust 1.99.1 or later and brings 95 packages. The first fetch
  (347 MB) and the first build took about three minutes each. On a slow or
  unsteady line the fetch can break off and starts over; on Windows
  `CARGO_NET_GIT_FETCH_WITH_CLI=true` got through where cargo's own had stalled.
- `App::headless_runtime` drives the real view with keys and clicks in a unit
  test, and `--snap` draws a named scene to a PNG. `--window-script` replays
  input in a real window; it found nothing the tests had missed, but its log
  named elements that lost their identity between frames.
- `rune::credentials` reaches the system's credential store, so the window needs
  no secret file.
- Rows of `virtual_rows` need a `GrowthSpec` on the same element, or the first
  frame panics.
