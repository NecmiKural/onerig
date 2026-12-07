# Concepts brief: images in prompts and multi-line input (step 44)

The owner's request, 2026-12-07: "We have an image-paste feature, right? When
I press Cmd+V on the Mac or Ctrl+V on Windows, the agent should see the image
I copied." It does not exist yet (section 2). This brief records the owner's
decisions and the direction for the design draft (`design_draft.md`, not
written yet).

## 1. Decisions already made (owner, 2026-12-07)

- **Three ways in:** pasting in the chat screen (Cmd+V on macOS, Ctrl+V on
  Windows), a photo sent to the Telegram bot, and pasting or uploading on
  onerig's web page (step 26b).
- **Every role sees the image:** the planner, the reviewer and the worker.
  A worker gets it through its own CLI's image input (for example a UI
  screenshot to build from).
- **A lane that cannot see images is skipped** for the next lane in the
  chain that can; with none left, the job stops with a message that names
  the lanes. Planner and reviewer chains follow the same rule.
- **Text input grows with it (owner, same day):** Shift+Enter starts a new
  line in the message instead of sending it, and a long paste is shown
  collapsed as `[Pasted text #1 +42 lines]`, as other harnesses do, and
  sent whole.
- Designed and built in a cloud session with `cheap-worker`, under the usual
  rules of `docs/STATUS.md`, after steps 36 and 37 land (they change
  `prompt.rs` and `run/execute.rs` too).

## 2. What exists today (checked at `d96d84b`)

- `crates/onerig/src/chat/mod.rs` `TerminalEvent` (about line 1135) has
  `Key`, `Click`, `Scroll`, `Resize` and `Ignore`; there is no paste event.
  `main.rs` starts the screen with `ratatui::init()`, which does not turn on
  bracketed paste, so pasted text arrives as key presses. A multi-line paste
  probably sends the message at its first newline (not tested).
- The input is one line: `chat/state.rs` `handle_key` (about line 573)
  sends on `KeyCode::Enter` whatever the modifiers, and `chat/render.rs`
  draws the input as a single row. There is no newline key and no collapsed
  form for a long paste.
- Nothing reads the clipboard, and no code path carries an image.
- Telegram: `chat/remote.rs` (about line 2185) reads only `message.text`;
  a photo is ignored.
- The web page (`remote/web.rs`, `remote/app.js`, `chat/remote_web.rs`)
  takes text only.
- `runner.rs` `Job` has `prompt: String`, and every adapter sends it on
  stdin.
- Image input of each harness CLI (help texts on the owner's Mac,
  2026-12-07):

| Harness | Image input |
|---|---|
| `codex` | `codex exec -i, --image <FILE>...` "image(s) to attach to the initial prompt" |
| `opencode` | `opencode run --file, -f` "file to attach to the message" |
| `claude` | `--input-format stream-json` (with `--print`) takes user messages whose content can hold image blocks; Claude Code can also open an image file by path with its Read tool |
| `agy` | `--input-format stream-json` exists (needs `--output-format stream-json`); whether its messages carry images is to confirm |
| `pi` | not installed on the Mac; to confirm on Windows |
| `command` | none; always skipped for a job with images |
| `hermes` | refused at run time already (step 42) |

## 3. Direction (to be drafted)

1. **The chat screen.**
   - Turn on bracketed paste and add `TerminalEvent::Paste(String)`; a text
     paste lands in the input whole, newlines included (this also fixes
     multi-line text paste).
   - Cmd+V on macOS and Ctrl+V in Windows Terminal belong to the terminal,
     not to onerig. With only an image on the clipboard, most terminals send
     nothing or an empty paste. So onerig reads the clipboard image itself on
     an empty paste and on a fallback key that does reach it (Ctrl+V on
     macOS and Linux, Alt+V on Windows, to confirm per terminal). Through
     the platform's own tools, no new crate if a command will do:
     `osascript` on macOS, PowerShell `Get-Clipboard -Format Image` on
     Windows, `wl-paste --type image/png` or
     `xclip -selection clipboard -t image/png -o` on Linux.
   - A pasted path to an image file (a file dragged into the terminal) is
     attached too, and `/image <path>` is the plain fallback.
   - The input line shows `[image 1]`; Backspace removes it.
   - **Multi-line input.** The input box grows with its lines up to a
     limit, then scrolls. Shift+Enter inserts a newline. Most terminals send
     Shift+Enter as a plain Enter unless onerig asks for the keyboard
     enhancement protocol (crossterm's `PushKeyboardEnhancementFlags` with
     `DISAMBIGUATE_ESCAPE_CODES`; supported by kitty, Ghostty, WezTerm and
     others, to confirm for Terminal.app, iTerm2 and Windows Terminal), so a
     key that every terminal tells apart is needed too: Alt+Enter or Ctrl+J,
     and a line ending in `\` followed by Enter.
   - **Long pastes collapse.** A paste over a few lines or a few hundred
     characters shows as `[Pasted text #1 +42 lines]` in the input and is
     expanded to its full text when the message is sent; Backspace on the
     label removes the whole paste. The transcript keeps the full text.
2. **Telegram.** `message.photo` (the largest size) and `message.document`
   with an image type are downloaded through `getFile`; the caption is the
   text. The Bot API serves files up to 20 MB.
3. **The web page.** Pasting (image items of the paste event) and a file
   picker in `app.js`, uploaded to onerig's loopback or Tailscale server
   under the page's existing authorisation, with a size limit.
4. **Storage.** Images are kept with the session (under `sessions_root`,
   `.onerig/sessions/<id>/attachments/`) and copied into
   `<worktree>/.onerig/attachments/` when a job needs them, since sandboxed
   workers read only the worktree. Never committed, never in a shadow
   commit, never in the reviewer's diff, and removed with
   `.onerig/handover.md`. PNG, JPEG, GIF and WebP only, told apart by their
   bytes and not by the file name, with a size and count cap.
5. **Jobs and adapters.** `Job` gets the image paths; each adapter passes
   them its own way (`codex -i`, `opencode -f`, image blocks or a path for
   `claude`, and so on), and says whether its lane can see images.
6. **Routing.** A job with images skips lanes that cannot see them, the way
   a lane out of quota is skipped, and the skip is logged.
7. **Hand-over and resume.** A hand-over to another lane lists the image
   paths; a resumed session already has them.
8. **Out of scope:** onerig sending images back to Telegram or the page.

## 4. Open questions for the draft

1. `claude`: image blocks through stream-json input (which changes how every
   Claude job sends its prompt), or the image's path for the Read tool?
2. Can onerig learn from the CLI whether a model sees images, or does a lane
   say so (`images = false` for a text-only model)? What is each harness's
   default?
3. The fallback key on each platform and terminal (Terminal.app, iTerm2,
   Ghostty, Windows Terminal), and whether an empty bracketed paste arrives
   at all when the clipboard holds only an image.
4. Size and count caps; whether large images are scaled down or refused.
5. How an image shows in the transcript and after `/resume` (a placeholder
   line with the file name).
6. Which terminals report Shift+Enter once the keyboard enhancement flags
   are pushed, which newline key works everywhere, and the size at which a
   paste collapses.

## 5. Slices (to refine in the draft)

1. The chat screen's text input: paste event, multi-line input with
   Shift+Enter (and the fallback keys), and collapsed long pastes. Small and
   useful on its own, so it can land first.
2. Images in the chat screen: clipboard image and `/image`, storage, the
   image paths on `Job`, the `claude`, `codex` and `opencode` adapters, and
   the routing skip.
3. Telegram photos.
4. The web page.
5. `agy` and `pi`, after their image input is confirmed.
