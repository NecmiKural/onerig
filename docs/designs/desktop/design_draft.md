# The desktop window

Built 2026-12-23. Step 60, the owner's idea ("ileride arayüz, UI
geliştirebiliriz şunu kullanarak: https://github.com/anomalyco/rune"), after the
web page grew. What Rune is and what it costs is in
`../inspirations/rune.md`.

`onerig-desktop [host:port]` opens one native window on a running onerig. It
shows every open session, the selected one's feed or diff, and its agents; it
sends messages and commands, approves a plan and stops a run. The work stays in
the terminal: closing the window stops nothing.

## 1. The decisions

- **A package of its own, in `desktop/`, outside the workspace.** Rune is a git
  dependency, and crates.io refuses a crate that has one. The `onerig` binary
  stays free of a GUI, as the non-goals say, and `cargo test --workspace` does
  not build a GPU stack. The price is a second `Cargo.lock` and a CI job of its
  own (section 5).
- **No new route.** The window is a second client of the web page's server
  (`crates/onerig/src/remote/web.rs`): `/events` as a long poll, `/diff`,
  `POST /send` and `POST /pair`. It sends the `Host` and `Origin` the server
  checks. So it needs `[web] listen` in `remote.toml`, and a change to those
  routes has two readers from now on (section 5 says what notices it).
- **The page's own pairing.** The window asks for the six digits of
  `/remote pair web`. The session cookie goes to the system's credential store
  (Windows Credential Manager, macOS Keychain, the Secret Service on Linux) as
  service `onerig.desktop`, one entry for each address, so a window opened again
  is still paired. `/remote unpair web` ends it like any other session. When the
  store refuses, the window says so and works until it is closed.
- **Plain HTTP to one address.** No redirect and no proxy is followed, so the
  session cannot leave for another host. As with the page, the address is
  loopback or Tailscale.
- **Rune is pinned to a revision.** `0.0.0-dev` has no stability promise. Moving
  the pin is a change of its own, with the pictures looked at again.

## 2. The threads

The window's thread never waits for the network.

- `follow` holds the long poll and hands each answer to the window. Another
  `boot` means onerig restarted: the answer was cut at the old place, so the
  window reads from the start. No answer means a try every two seconds; a 401
  ends the thread and shows the pairing screen, and a new pairing starts it
  again.
- `serve` sends what the window asks, one request after the other, so a line
  typed after `/tab 2` arrives after it.

`State` (`desktop/src/state.rs`) knows no network and no drawing. A key or a
button changes it or puts an `Ask` in a channel, which is what the tests read.

## 3. What it shows

Three columns under one header, in the look of `../village.md` ("The look"):

| Place | Holds |
|-------|-------|
| header | how many sessions work, need the owner and rest; the connection |
| sessions | number, name, state, and which one is the remote target |
| feed | the remote feed; lines of other sessions are dimmed. The diff takes its place while it is open |
| prompt | a message or command for the target. A draft stays with its session |
| inspector | state, progress, what is asked, the agents as a tree, tokens and cost, actions |

Only the target takes a message, as on the page: with another session selected
the prompt says so and `t` makes it the target. A line carries the session it
was written for (`expected`), so one that arrives after the target moved is
refused and stays in the prompt.

When a session starts to need the owner, the window asks the system for
attention (a flashing taskbar button on Windows), once.

## 4. The keys

`1` to `9` and `j`/`k` select a session, `m` goes to the prompt, `/` starts a
command, `n` and `s` start `/new` and `/settings`, `t` makes the session the
target, `d` opens and closes the diff, `[` and `]` walk its tasks, and `Esc`
leaves a field. They are letters again while a field has the focus. A Turkish or
German keyboard types `[` with AltGr, which arrives as Ctrl and Alt, so a held
modifier is judged by Rune's `is_command_chord`. **Approve plan** and
**Stop** have no key, and Stop needs a second press.

## 5. The checks

Run them in `desktop/`, with Rust 1.99.1 or later:

```text
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo run -- --snap window.png --scene live --size 1240x760 --scale 1.5
```

- **One set of examples for both sides**, in
  `crates/onerig/tests/fixtures/window/`: what the window asks, and a session
  and a diff with every field filled. onerig's test
  (`the_desktop_window_is_answered_as_its_fixtures_say`) checks that it takes
  and gives exactly that; the window's
  (`the_window_asks_and_reads_what_onerig_is_tested_with`) that it asks exactly
  that and reads every field. The window reads a missing field as its default,
  so without this a renamed field would only show as an empty place.
- `.github/workflows/desktop.yml` runs the first three commands on Linux, macOS
  and Windows when `desktop/` or the examples change. It is not part of `test`,
  which releases wait for: Rune is pre-release and the window is not published.
  So automerge does not wait for it either.
- `link.rs` with its two threads is tested against a small socket server and
  Rune's in-memory credential store, `state.rs` on its own, and the window
  through Rune's headless runtime: real key presses and clicks, no screen.
- `scenes.rs` has five made-up states (`live`, `plan`, `diff`, `pairing`,
  `connecting`). A debug build draws one to a PNG; look at it after each change
  of `view.rs`.
- The window was also run on Windows against a real `onerig` with scripted
  lanes: the code typed, a message sent, its plan approved with the button, the
  file written, the diff opened, and the window opened again without a code.

## 6. Left for later

Not built, in the order they seem worth it:

1. An app bundle or installer (`rune bundle`), an icon and signing. The plain
   program is a download since step 61 (`../packages/design_draft.md`).
2. System notifications and a tray icon, for a window that is closed.
3. Images dropped on the prompt, and the settings as a form. `/settings` works
   from the prompt today.
4. The village map. The sessions list says the same in less room.

Not tried: a visible window on macOS (on Linux it was only opened, under WSL,
without an onerig to talk to), a real harness, an address on Tailscale, a screen reader.
