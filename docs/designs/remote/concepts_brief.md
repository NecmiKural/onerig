# Remote control: the owner's decisions

Build step 26 (and 26b). Recorded 2026-12-02.

## The idea (owner, 2026-12-01)

Drive onerig from a phone, like the remote control of Claude Code, Codex,
Antigravity or opencode, or from Telegram like hermes and openclaw.

## Rules that were already set

- onerig has no cloud relay of its own (a non-goal in `docs/STATUS.md`).
- Only the owner is accepted.
- The M365 proxy is never exposed.

## Decisions of 2026-12-02

1. **Telegram first (step 26).** A Telegram bot that the owner creates with
   BotFather. onerig polls Telegram's Bot API outward; it opens no port and
   runs no server. Messages pass through Telegram's servers, which the owner
   accepts by turning the bot on.
2. **Then a local web page (step 26b)**, reached from the phone over the
   owner's own private network (Tailscale or the like). No third party sees
   the messages.

Everything else in the design notes is proposed by the builder and reviewed;
the owner can overrule any of it.
