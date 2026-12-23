# Downloads and version notes

Built 2026-12-23. Step 61, the owner's request ("release'lerde Mac, windows,
linux için paket çıkartıp versiyon notlarını falan çıkartmak gerekir CI ile").
Before it, onerig came only from `cargo install`, and the desktop window only
from a checkout and a 350 MB download.

A release now also makes a GitHub Release, `vX.Y.Z`: ready-made programs,
`SHA256SUMS`, and notes. crates.io gets the crates as before, and first.

## 1. What is in it

| Target | Built on | Archive |
|---|---|---|
| `aarch64-apple-darwin`, `x86_64-apple-darwin` | macOS | `.tar.gz` |
| `x86_64-pc-windows-msvc` | Windows | `.zip` |
| `x86_64-unknown-linux-gnu` | Ubuntu 22.04 | `.tar.gz` |

Two archives for each: `onerig-<target>` with `onerig` and `onerig-gateway`, and
`onerig-desktop-<target>` with the window. README and licence are in both, and
there is no folder inside, so one `tar` command puts the programs where they
belong.

## 2. The decisions

- **No version in a file's name.** `releases/latest/download/<name>` then always
  leads to the newest one, and the README's links never go stale. The tag, the
  title and `onerig --version` name the version.
- **A workflow of its own, `packages.yml`, called by `release.yml`.** The crates
  are out before a package is built, so a failed build costs no release. Run by
  hand with a release commit it makes up for one that failed. A pull request that
  touches the packaging builds everything and publishes nothing.
- **The window may be missing.** It stands on a pre-release framework. If it does
  not build, onerig's own packages still go out.
- **The oldest Ubuntu image.** A Linux program needs the C library it was built
  with or a newer one. Built on 22.04, both ask for glibc 2.35 at most.
- **Windows programs carry their C runtime** (`crt-static`). Without it they need
  `VCRUNTIME140.dll`, which a fresh Windows does not have.
- **Notes come from the commits.** `feat` and `fix` commits appear with their
  bodies, which here say why; the rest is a list of subjects. Nobody writes notes
  twice, and a thin commit message shows. `@name` is broken up, so a note never
  notifies a stranger.
- **The script checks what it built.** `package.sh` asks the new `onerig` for its
  version, where the processor allows it. On an Apple Silicon Mac this also
  catches a program whose signature `strip` has broken.

`package.sh` runs on a computer too: `.github/scripts/package.sh onerig
x86_64-pc-windows-msvc` leaves the archive in `target/packages/`.

## 3. Left for later

1. Signing: an Apple Developer ID with notarization, and a Windows certificate.
   Both cost money each year and are the owner's to buy. Until then a browser
   download gets a warning on both systems; the README says what to do. An
   antivirus may go further: on 2026-12-23 Kaspersky's heuristics removed some of
   onerig's freshly built test programs on Windows, though none of the packaged
   ones.
2. `/update` for a downloaded onerig. Today it answers "update it the way you
   installed it".
3. An app bundle, an installer and an icon for the window (`rune bundle`).
4. Linux on ARM.
5. The licence texts of the libraries inside the programs.

0.2.62 was the first release made this way; the packages took 11 minutes. Not
tried: the window on a Mac, anything on an Intel Mac, and running `packages` by
hand for a release that failed.
