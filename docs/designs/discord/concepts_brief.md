# Concepts brief: remote control from Discord (step 26e)

Owner's idea, 2026-12-03: "Besides Telegram we could support a Discord bot.
There, each text channel under a certain category could be its own session.
Maybe the bot opens its own category and a channel on the first match, and
after that every channel opened under that category in Discord becomes a
session, so both the bot and the user can open one."

Comes after the Telegram steps 26c (commands, menu, buttons) and 26d (one
topic, one session); design `docs/designs/remote-commands/design_draft.md`.
Discord reuses their pieces: the command table, the typed forms behind
buttons, the offers, the session map, the per-tab outbound.

## Direction (to be drafted)

1. **A server of the owner's own.** The owner makes a Discord application,
   turns on its Message Content intent (privileged, but a bot in fewer than
   100 servers turns it on in the Developer Portal without review), and
   invites it to a server with View Channels, Send Messages, Read Message
   History, Manage Channels and Manage Roles. The token comes in
   `ONERIG_DISCORD_TOKEN`, read once at start and removed from the
   environment, like Telegram's.
2. **Pairing.** `/remote pair discord` on the screen shows a code; the owner
   sends `/pair <code>` in any channel the bot can see. onerig keeps the
   server id and the owner's user id in `remote.toml` under `[discord]`.
   Only the owner's messages are ever handled.
3. **Its own category.** On pairing, the bot creates a category "onerig"
   that only the owner and the bot can see (permission overwrites: deny
   View Channel to @everyone, allow it to the owner and the bot), and a
   first channel for the phone's target tab. Channels made later under the
   category inherit that privacy, so the planner's answers stay between the
   owner and the bot even on a server with other members.
4. **One channel, one session.** A channel the owner creates under the
   category opens a new tab and session; a message in a channel goes to its
   session (reopened when needed); each tab answers in its channel. `/new`
   and `/resume` have the bot create the channel, and `/title` (plus
   first-message auto-titling for untitled sessions) renames the mapped
   channel as well as Telegram topics. Discord, unlike Telegram, reports a
   deleted channel (`CHANNEL_DELETE`), so the map is cleaned at once.
5. **The same commands.** Registered as the server's slash commands (they
   show in Discord's "/" menu with their descriptions) via diff-based
   ("safe") startup sync so unchanged commands are not rewritten on every
   start (see `docs/designs/inspirations/hermes-agent.md`), with buttons as
   message components; a press arrives as an interaction and is answered
   within Discord's 3 seconds.
6. **No port, as before.** Discord delivers events over its Gateway, a
   WebSocket the bot opens outward; interactions come over it too, so no
   public endpoint is needed. This adds one dependency, a WebSocket client
   (`tungstenite` with rustls; onerig has `ureq` and `tiny_http` today),
   plus the Gateway's heartbeat, resume and reconnect handling.

## The owner's answers, 2026-12-03

7. **A DM works too.** In a direct message with the bot (no channels there)
   onerig works like the Telegram chat without topics: one target tab,
   `/tab`, `/new` and `/resume` move it.
8. **Telegram and Discord at the same time**, as Telegram and the web page
   run together today (R3): each has its own pairing, offers and outbound;
   a tab answers on every channel it is mapped to.
9. **A channel moved out of the category ends its mapping**, as a deletion
   does (Discord reports the move as `CHANNEL_UPDATE` with a new
   `parent_id`); its session stays on disk and `/resume` can give it a new
   channel.

## Voice (owner's idea, 2026-12-07)

The owner would like to talk to a session by voice in Discord, each session
with its own voice channel, while seeing what the agent does. What Hermes
Agent and OpenClaw do, what the platforms allow and what fits onerig are in
`docs/designs/inspirations/voice.md`; the direction from it:

10. **A voice channel beside each session's text channel**, same name, under
    the private category (its permission overwrites keep it private). The
    bot joins when the owner enters and leaves when the owner goes; it hears
    only the owner, writes the transcript into the session's text channel,
    and handles the speech like a typed message there, so commands, offers
    and approvals work the same. Replies are spoken only as short summaries;
    plans, diffs and code stay text. Plain speech-to-text and text-to-speech
    first; a realtime voice model is a later, separate choice.
11. **No screen sharing from the bot**: Discord has no Go Live for bots,
    and the selfbot route is against its terms. The bot posts the link of
    onerig's web page (step 26b) in the voice channel's chat instead, so the
    owner watches there while talking.
12. **Open**: speech-to-text through a configured command or a provider key;
    spoken replies or text only; Discord voice (UDP, Opus, DAVE encryption)
    in the main binary, behind a cargo feature, or in a companion binary
    (`voice.md` sections 4 and 5).
