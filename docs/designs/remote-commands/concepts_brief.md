# Concepts brief: phone commands with a menu (step 26c)

Owner's ask, 2026-12-03: "Telegram should have a set of commands I can use.
Hermes has them; I can tap the menu and see them even when I do not know
what they are: /model, /update, /new, /resume, /help."
References: NousResearch/hermes-agent (`hermes_cli/commands_platforms.py`,
`telegram_bot_commands`) and openclaw/openclaw.

Builds on step 26 (Telegram remote control) and 26b (the local web page),
design `docs/designs/remote/design_draft.md`. Its rules stay: the phone gets
an allowlist, the paired private chat only, no port, plain text out.

## Agreed direction

1. **A menu.** The bot registers its commands with a one-line description
   each (Telegram `setMyCommands`), so the "/" button in Telegram lists
   them. A command picked from the menu without its argument answers with
   its usage or its choices, never "not from remote control".
2. **`/help`** lists the phone's commands with their descriptions.
3. **`/new`** opens a new tab on the screen and makes it the phone's target
   tab.
4. **`/resume`** shows recent sessions as buttons; tapping one opens it in a
   tab (as `/sessions` does on the screen) and targets that tab.
5. **`/model`** shows which lane and model each role uses, and lets the owner
   change a role's lane and model with buttons (owner's choice: show and
   change, not show only).
6. **`/profile`** lists the saved profiles as buttons and switches to the
   one tapped (owner's addition: profiles get their own command, `/model`
   stays about roles).
7. **`/update`** installs the newest onerig and reopens the screen, as the
   screen's `/update` does, and refuses while work runs. The phone is told
   the new version once the screen is back.
8. **Choices are buttons** (Telegram inline keyboards; owner's choice over a
   numbered list). A tapped button passes the same checks as a typed
   message.
9. **Bug fixed with it:** `/update` reopens onerig without the Telegram
   token today (it is read once and removed from the environment), so
   remote control stops after every update. The reopened onerig must get
   the token back.

## Topics (step 26d), the owner's follow-up the same day

"Telegram has topics; could each topic be a new chat, a new session, so I
switch between chats without /resume?" Telegram's Bot API has topics in a
private chat with a bot since 9.3, bots create them there since 9.4, and
`setMySettings` turns the mode and a topic sidebar on since 10.5. The owner
chose **topics in the private chat** over a group (a group shows the
planner's answers to every member, needs privacy mode off or the bot made
an admin, and would break the "paired private chat only" rule).

10. **One topic, one session.** A topic the owner creates in Telegram
    opens a new tab and session; a message in a topic goes to that topic's
    session (reopening it in a tab when needed); each tab's answers go to
    its own topic. `/new` and `/resume` give the session its own topic.
    Without topics everything works as in 1-9.

## Out of scope

- The screen's other commands on the phone (`/raw`, `/config`, `/memory`,
  `/close`, `/quit`, `/mouse`, `/remote`): not asked for.
- Editing worker chains, providers or thinking from the phone: `/model`
  changes a role's lane and model only.
- Buttons on the web page (26b): it shows the same choices as text lines,
  each with the command to type.
