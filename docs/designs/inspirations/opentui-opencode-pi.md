# What onerig's TUI can take from OpenTUI, OpenCode and pi

Notes of 2026-12-16, the owner's ask ("TUI tasarımını güzel yapalım falan
demiştik ya ... şunu kullanabiliriz belki: https://opentui.com ... opencode
bunu kullanıyor ... sadelik açısından bu da çok iyi: pi ... kullanmasa da"):
what these three actually are, what their screens do that onerig's does not,
and what is worth borrowing into the ratatui screen.

Read on 2026-12-16:

- **OpenTUI** (`anomalyco/opentui` at `514532a`, release v0.9.18): the
  opentui.com docs — Getting started, Components, the Rust binding overview
  and Install/link/ship — and the repository README. The Rust "Widgets and
  layout" page failed with HTTP 503 and was not retried, so the widget list
  below comes from the Components page.
- **OpenCode** (`anomalyco/opencode` at `35db9eb`, branch `dev`):
  `packages/tui`'s package.json, `src/app.tsx` (imports and providers only),
  `src/theme/{color,system,v1}.ts`, `src/ui/dialog.tsx` (Dialogs, headers,
  buttons, footer), `src/component/{one-cell-spinner.tsx,patch-diff.tsx,
  dialog-theme-list.tsx}`, `src/routes/session/sidebar.tsx`,
  `src/component/session-frame.tsx`. Not read: the rest of `packages/tui`,
  the React/Solid bindings, the `packages/ui` web components, and the
  "new-designs" config surface (only its `useNewDesigns` checks were seen).
- **pi** (`earendil-works/pi` at `72a60fa`, branch `main`):
  `packages/tui/README.md` and the component list (`src/components/`, plus
  `select-list.ts` UI shape); `packages/coding-agent/docs/themes.md` and
  `how-pi-works.md`; `src/modes/interactive/theme/dark.json`,
  `components/{footer.ts,custom-editor.ts,status-indicator.ts,
  tool-execution.ts,bash-execution.ts,thinking-selector.ts,
  user-message.ts,assistant-message.ts}` (some only at their heads).

Nothing was installed or run, and no screenshots were viewed; visual claims
below come from source and docs, not from a live terminal.

## 1. What each one is

### OpenTUI: a native TUI renderer with a Rust binding

A Zig core exposes a C ABI; TypeScript (`@opentui/core`),
React/Solid renderers, and Rust (`opentui`/`opentui-sys`, on crates.io from
0.9.6) drive the same native renderer. It keeps a node tree, lays it out
with flexbox (Yoga), draws only changed cells, and exposes components for
Text/Box, Input/Textarea, Select/TabSelect/Slider, ScrollBox/ScrollBar,
Code/Markdown/Diff (tree-sitter grammars bundled for JS/TS/TSX/Markdown/Zig/
Rust and extensible), images/video/audio, ASCII fonts, an embedded terminal,
and a `FrameBuffer`. It has a headless test harness (`TestApp`).

What matters for onerig is the **distribution model**: the crates link a
native library they do not build. A Rust app has to download the
`opentui-native-v<version>-<platform>.zip` for the host from GitHub Releases
(or build it with Zig in a checkout) and point `OPENTUI_LIB_DIR` at it;
the release archive carries Yoga, FFmpeg (LGPL) and other notices, and the
Windows GNU targets always need `opentui.dll` beside the `.exe`. The Rust
crate needs Rust 1.88 or later.

### OpenCode's TUI: a dense production app on OpenTUI

`@opencode/tui` is a Solid app rendered through `@opentui/solid`. Its design
is a **surface system**:

- Theme is semantic (`theme.background.*`, `theme.text.*`,
  `theme.background.action.primary.focused`, `theme.surface("dialog")`), not
  hard-coded colours at call sites. The default `system` theme is generated
  from the terminal's reported default background/foreground and 16 ANSI
  colours (`theme/system.ts`); it decides light/dark from the background's
  luminance and tints diff/selection backgrounds from the ANSI red/green
  (`theme/color.ts` `tint`). On top of that `theme/v1.ts` bundles 32 named
  themes (aura, catppuccin, github, gruvbox, nord, solarized, tokyo-night,
  …) with a theme picker that previews on move and restores on cancel.
- Dialogs (modals) have size classes: `medium` 60, `large` 88, `xlarge`
  116 columns, capped at `width - 2`, with a top gap of a quarter of the
  screen height. When content cannot fit, `fit` raises the dialog and then
  switches to a `tight` layout (no top padding, no inner gaps) before any
  row is cut. Dialogs sit on a dimmed backdrop (`backgroundColor` with
  alpha 150), show a header with the title and a muted `esc` close label,
  and put **secondary hints on the left, primary actions on the right**
  (`DialogFooter`/`DialogButtons`), with the active button filled.
- The session frame shows a **sidebar automatically when the remaining width
  is over 120 columns**, toggled and resizable; the sidebar has the session
  title at the top, a scrollable body, and a footer slot. Another process
  shows a vertical tab rail (`session-tabs-rail.tsx` exists; its body was
  not read).
- `one-cell-spinner.tsx` animates a single cell (1×1 box) with alpha-level
  pulses instead of a wide status string; `patch-diff.tsx` renders diffs
  with a line-number gutter, hunk header bars and `DiffRenderable`'s
  add/remove backgrounds, virtualising large added patches.

### pi: a deliberately small screen with its own tiny TUI library

pi's `@earendil-works/pi-tui` is a component-based library with differential
rendering, a main-screen and an alternate-screen renderer, synchronized
output (CSI 2026), bracketed paste, inline images (Kitty/iTerm2), OKLCH/OKHSL
colour math with truecolor/256/16-colour output modes, and a small set of
components (Text, Input, Editor, Markdown, Loader, SelectList, SettingsList,
Image, Box, Container, stacks, ScrollView). It is a library, not a full app
framework. The coding-agent screen built on it is the minimalist example the
owner pointed at:

- **Two-line quiet footer** (`footer.ts`): line 1 is dim `~/path (branch) •
  session name`; line 2 is dim stats on the left (`↑12.3k ↓1.2k R4.5k W0
  CH22.0% $0.031 12.4%/200k (auto)`) and the model (and thinking level, or
  the routed model) **right-aligned** on the same line; a third dim line is
  only added for extension statuses. Context percentage is coloured normal
  up to 70, warning above 70, error above 90.
- **Working state inside the editor's top border** (`custom-editor.ts`):
  the editor owns its rounded top border and embeds the spinner/status text
  in it (`── ⠋ Working… (esc to interrupt) ────`); when text is hidden above,
  an `↑ N more` label is centred in the same border. The spinner is a single
  `Loader` component; `status-indicator.ts` gives working/retry/compaction
  their own spinner and message colours.
- **Tinted boxes for tools**: each tool call is a `Box`/`Text` with a
  semantic background — `toolPendingBg`, `toolSuccessBg`, `toolErrorBg` —
  and `toolTitle`/`toolOutput` foregrounds; user messages get
  `userMessageBg` and custom messages a violet background. Bash output has
  the same bordered box with `bashMode` or `dim` border colours.
- **Semantic theme built from the terminal** (`docs/themes.md`): the default
  `system` theme queries the terminal's default fg/bg and 16 ANSI colours,
  takes each colour's hue from one ANSI colour, and sets lightness for at
  least 4.5:1 contrast on the reported background and every panel; it
  re-queries on a terminal light/dark change. It falls back to ANSI indices
  when the terminal does not answer. Built-ins are `system`, `dark`, `light`;
  custom themes are strict JSON with role tokens and OKHSL variables.
- Thinking levels have their own colour scale (`thinkingOff` … `thinkingMax`
  in `dark.json`), and selectors are searchable two-column lists (label plus
  description, e.g. thinking levels with "~8k tokens" hints).
- Key hints are formatted as dim key + muted description
  (`keybinding-hints.ts`), the same shape onerig already uses in its footer.

## 2. Where onerig's TUI stands

Today (`crates/onerig/src/chat/{render,style,state,tabs}.rs`, design 8a and
the 2026-12-15 look changes):

- Two top rows: a horizontal tab bar (switches, close ×, `+ New`, fitted
  labels with hidden-count arrow targets on narrow screens) and a title row
  with `◣ onerig v…` on the left and the single state/remote/run-progress
  cluster on the right. Conversation below, no frame, role-coloured `┃`
  bars and an owner `❯` prompt; inline markdown (bold/italic/code/link/
  bullets/fences) but code text is plain yellow and there is no syntax
  highlighting.
- Right panel from 80 columns (36 wide; 50 from 110): bounded ` Tasks `
  and ` Lanes ` cards with active-plan marks, lane dots and quota cells.
  Hidden below 80 columns.
- Input: rounded frame whose border colour carries turn state (amber while
  busy, magenta for a waiting plan, accent otherwise), with the mode/model
  chip in the top border, wrapped multi-line input; centered modals with an
  accent rounded frame, accent bold title, selected row reversed, and a
  `list_window` that shows `↑ N more`/`↓ N more` when a list is taller than
  the popup.
- Footer: one key-hint row (`Enter send · /model providers · @lane <task> ·
  PgUp/PgDn scroll · /quit exit`), accent keys, muted descriptions.
- Colours are fixed 16-colour ANSI roles in `style.rs` (`ACCENT` cyan,
  `MUTED` dark grey, owner green, planner magenta, reviewer yellow, lane
  cyan/blue family); no background tints, no theme query, no scrollbar.
- What is already as good as the references: calm unframed conversation,
  semantic speaker colours, accent+muted key hints, scroll window in modals,
  working spinner and elapsed time, context chip in the input border.

## 3. What is genuinely missing, mapped to onerig

| Idea (source) | onerig today | What it would mean here | Cost |
|---|---|---|---|
| System theme from terminal colours with contrast floor (pi `themes.md`, OpenCode `theme/system.ts`) | Fixed 16-colour roles; readable in light/dark because ANSI colours are the terminal's | Keep ANSI as the base; compute/choose tinted surfaces from it and pick surface/foreground pairs that keep contrast; optionally query terminal bg/fg with a safe fallback | Medium: terminal queries are delicate on legacy Windows consoles; needs fallback tests and `style.rs` token pass |
| Semantic surfaces / tinted boxes (pi `tool*Bg`, `userMessageBg`; OpenCode diff tints) | Flat text with bars/icons; tool status only in the icon colour | Subtle backgrounds for owner messages, failed/succeeded tool results, selected rows, diff add/remove, waiting-plan block | Low–medium: `style.rs` + `render.rs` row construction, render tests at 80/120 cols |
| Diff card with gutter/hunk header (OpenCode `patch-diff.tsx`; pi `toolDiff*`) | `/diff` prints plain text in the transcript (practical-ux item 1) | `/diff` modal: line-number gutter, hunk header bar, `+`/`-` rows with tinted background, scroll window; reuses existing `diff.patch` reading | Medium: new view module + key handling + tests; no new dependency |
| Searchable pickers with descriptions and sized dialogs (OpenCode `DialogSelect` 60/88/116, tight fallback, left-secondary/right-primary footer; pi `SelectList` + filter) | `list_window` scroll only; one-line footer; fixed modal sizing | Type-to-filter in `/model` and command palette; second column for model ids/providers; right-aligned primary action + left secondary hints; compact "tight" mode on short terminals | Medium: picker state, key routing, resize-aware modal height, render tests |
| Working state in the input border (pi `CustomEditor.renderTopBorder`; OpenCode one-cell spinner) | Busy line in the transcript + header state + spinner in transcript busy line | Show spinner/elapsed in the input top border next to the context chip, so the input itself reports work; keep the transcript busy line | Low: `render_input` border title composition; tests |
| Quiet two-line bottom footer (pi `footer.ts`) | Header carries brand + status; footer only hints; cwd/branch not shown | Bottom row with dim `path (branch) · session` and tokens/cost/context + model right-aligned; top row keeps tabs and state | Medium–high: layout rows and many render/state tests change; a visible redesign the owner must want |
| Vertical tab rail / auto sidebar on wide screens (OpenCode `session-frame.tsx`, `sidebar.tsx`) | Horizontal fitted tab strip; fixed panel width | On ≥120 cols show a vertical tab list with titles/unread dots and let the panel/sidebar be resizable; horizontal stays for narrow | High: duplicated layout, mouse targets, test matrix; only if many tabs are the norm |
| Syntax-highlighted code / markdown (OpenTUI `Code`/`Markdown` with tree-sitter; pi `syntax*` tokens) | Inline markdown; fenced code yellow; no highlighting | Tree-sitter-like highlighting in Rust would add a parser dependency and background work; tinted code blocks are the cheap 80% | High for full highlighting; low for tinted block backgrounds |

## 4. What is worth taking, cheapest first

1. **Semantic colour tokens in `style.rs` + subtle tinted surfaces**
   (pi's `theme` role names, OpenCode's diff/user tints). Keep the
   16-colour base so light and dark terminals stay readable; add a small
   token layer (surface, surface-strong, owner/tool-success/tool-error/diff
   backgrounds, selected row) and paint the owner block, tool-result lines,
   selected modal rows and diff rows with it. Test the rendered cells, not
   just the strings. No terminal queries yet; add them only if the tinted
   surfaces need contrast correction on a real terminal.
2. **Working state in the input border + one-cell spinner** (pi/OpenCode).
   Compose the input's top border title from `context_chip` plus
   `⠋ <action> · <elapsed>` while busy, drop the duplicate header spinner if
   it reads cleaner; keep the transcript busy line for /stop hints. Small,
   visible, low risk.
3. **Searchable, described pickers and sized dialogs** (OpenCode/pi).
   Type-to-filter in the `/model` list and command palette, a muted
   description column (model label, provider/quota), modal size classes
   (60/88/116 capped to screen) with a tight fallback under ~16 rows, and a
   footer split into secondary hints left / primary action right. This is
   the largest usability win for the 17-row Claude list and 32-command
   palette.
4. **A diff card for `/diff`** (OpenCode `DiffRenderable` / pi tool diffs).
   Wrap the already-read patch in a modal with a gutter, hunk headers and
   tinted add/remove rows. No dependency; turns an existing plain dump into
   the most "designed" part of the screen.
5. **Quiet footer** (pi) only if the owner wants a bigger visual shift:
   move durable context (cwd/branch, tokens/context, model) into a dim
   bottom status line and keep the top row for tabs/state. It is the change
   that most makes the screen feel like pi, but it touches layout and many
   tests.
6. **Vertical tab rail** only if 12-tab sessions become common; skip until
   then.

The recommended first bundle is 1 + 2 + 3 + 4: they keep the calm design 8a
voice, touch `style.rs`/`render.rs`/picker and `/diff`, and need no new
dependency. The quiet footer (5) is a separate design decision.

## 5. Could onerig actually use OpenTUI?

OpenTUI has a real Rust binding now, so the question is not absurd, but it
is a **rewrite + distribution change**, not a dependency swap:

- `cargo install onerig` from crates.io would stop being a pure-Rust build:
  the user (or a build script) needs the platform native archive and
  `OPENTUI_LIB_DIR`; the archive carries Yoga/FFmpeg/LGPL notices, Windows
  GNU needs `opentui.dll` beside the binary, and static links pull a
  prebuilt C++ runtime. onerig currently ships as a single Rust executable
  with no native runtime and CI runs on Linux/macOS/Windows with plain
  `cargo`; every release job and every user install would need the new
  fetch/ship step.
- The screen is ~13k lines across `render.rs`/`style.rs`/`state.rs`/
  `tabs.rs`/`terminal.rs` with behaviour encoded in ratatui geometry:
  mouse selection mapped to conversation content rows, wrapped-line copy,
  macOS Option/escape handling, kitty keyboard flags, suspend/resume for
  `/raw`, and hundreds of `TestBackend` assertions. OpenTUI's flexbox and
  node tree would replace that layer and its tests; it is not a drop-in
  renderer under the existing `View`.
- What it would buy: Flexbox layout, prebuilt diff/code/markdown renderables
  with tree-sitter highlighting, scrollbars, native images/video/audio,
  embedded terminal, and an in-memory test harness. onerig needs only the
  diff/code and layout parts today; the rest is unrelated surface (and
  video/audio conflicts with the calm single-binary goal).
- Recommendation: **do not migrate now**. Borrow the design ideas above in
  ratatui. Revisit only if an onerig feature needs native media, an embedded
  terminal, or rich syntax-highlighted code as a core goal; then prototype
  one screen behind an experiment, never a big-bang swap, and use pi-tui
  as the complexity ceiling (it is a small library, not a framework).

## 6. What to refuse

- **A theme family and custom theme JSON** (OpenCode's 32 themes, pi's
  user themes): onerig has an audience of one and already follows the
  terminal's 16 colours; a theme schema is configuration surface with no
  user. A single `[ui]` accent/tint setting later, if ever.
- **Fixed RGB palettes** for beauty: they break light/dark terminals and
  the existing "terminal's own colours, never RGB" rule in design 8a.
- **Animations, video, audio, title shimmer, sparkles**: contrary to the
  calm screen; CPU/tests/terminal-support cost for little.
- **Switching the screen to OpenTUI** (section 5) or running two TUI stacks.
- **Configurable keybindings/panes** (repeats practical-ux's refusal) and
  pane resizing/sidebar terminal panes (OpenCode's app-shell surface):
  onerig is a chat + panel, not a terminal multiplexer.
- **Vertical tabs now**: horizontal fitted tabs work; revisit only with a
  real many-tab complaint.

## 7. The owner's decision

Open: which of section 4 to build and in what order, and whether the quiet
pi-style footer (5) belongs in the next look. The recommended first bundle
is 1–4 (tokens/tints, working state in the input border, searchable pickers,
diff card) with the existing calm layout; nothing in it changes the layout
rows or adds a dependency.
