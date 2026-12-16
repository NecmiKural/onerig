# Rune: a possible desktop UI framework

Read on 2026-12-16 from <https://github.com/anomalyco/rune> (repository home
and README, default branch `dev`); nothing was installed or run.

Owner's ask: "ileride arayüz, UI geliştirebiliriz şunu kullanarak:
https://github.com/anomalyco/rune". This note records what Rune is and what
adopting it for an onerig UI would cost; nothing is designed or built from it
yet.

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

## Refused for now

Nothing is implemented from this note; the owner picks whether and when a
Rune-based UI is worth a design.
