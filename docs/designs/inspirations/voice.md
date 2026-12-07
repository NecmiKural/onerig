# Voice and a shared screen for the remote: what Hermes Agent and OpenClaw do

Notes of 2026-12-07. The owner's idea: "When we add Discord support, could
the agent share its screen in a voice channel? We would talk to the agent in
the voice channel, by voice and not only in writing, while it shares the
screen. Each session would open its own voice channel. If possible, Telegram
too. Let us see whether Hermes or OpenClaw did something like this; if they
did, we take ideas from them, if not, we build it ourselves."

Read for this note, neither installed nor run:

- Hermes Agent ([NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent))
  at `a15aacf`: `website/docs/user-guide/features/voice-mode.md`,
  `website/docs/user-guide/features/bot-screen.md`, the file list of
  `plugins/platforms/discord/` and `plugins/platforms/telegram/`.
- OpenClaw's documentation, fetched on 2026-12-07:
  [Discord voice channels](https://docs.openclaw.ai/channels/discord/voice-channels),
  [Google Meet plugin](https://docs.openclaw.ai/plugins/google-meet), and the
  page index [llms.txt](https://docs.openclaw.ai/llms.txt).

The owner has decided nothing yet beyond writing this down (section 5).

## 1. What the two projects do

### Hermes Agent

- **Discord voice channels.** `/voice join` (alias `/voice channel`) brings
  the bot into the voice channel the user is in; `/voice leave` and
  `/voice status` exist too. The bot listens to each user's audio
  separately. When a user stops speaking (1.5 s of silence after at least
  0.5 s of speech), it transcribes the speech (local Faster-Whisper with no
  key, or Groq, OpenAI and others), runs it through the agent like a message,
  and speaks the reply in the channel (Edge TTS and NeuTTS without a key,
  ElevenLabs or OpenAI with one).
  - Transcripts go to the text channel where `/voice join` was typed, as
    `[Voice] @user: …`, and the reply is posted there as text as well as
    spoken.
  - The bot stops listening while it speaks, so it does not hear itself.
  - Only allowed users or roles are heard; other people's audio is ignored.
  - Discord voice is end-to-end encrypted with the DAVE protocol; Hermes's
    receiver decrypts it (`plugins/platforms/discord/adapter.py`).
- **Voice messages on Telegram and Discord.** A voice message is
  transcribed and handled as text. `/voice on` answers a voice message with a
  spoken voice message, `/voice tts` answers every message that way,
  `/voice off` turns it off. Telegram gets an Opus/OGG voice bubble.
- **No calls on Telegram.** The Telegram plugin has no voice-chat or call
  code.
- **"Bot Screen" is not Discord screen sharing.** On a headless Linux
  gateway host, each bot gets its own Xfce desktop (TigerVNC), streamed into
  Hermes's own desktop app, where the owner can watch and take over. Nothing
  is streamed to Discord or Telegram.

### OpenClaw

- **Discord voice channels.** `/vc join`, `/vc leave`, `/vc status`.
  - **By default each voice channel has its own session**, which is the
    owner's idea. A setting (`voice.agentSession`) can instead make a voice
    channel the microphone and speaker of an existing text channel's session.
  - The bot can join on its own: when the first person enters a configured
    channel and leave after the last one goes (`autoJoin`, `whenOccupied`),
    or follow chosen users from channel to channel (`followUsers`).
  - Its default mode puts a realtime voice model in front: that model handles
    turn-taking and interruptions and sends real work to the agent through a
    tool (`openclaw_agent_consult`), then speaks the answer. A plain
    speech-to-text and text-to-speech mode (`stt-tts`) exists too.
  - DAVE encryption is a setting (`daveEncryption`), with a tolerance for
    packets it cannot decrypt.
  - When a call ends while a reply is still running, the reply finishes in
    the voice channel's own text chat; if the bot cannot post there, the
    reply is dropped, never sent elsewhere.
  - The session gets the participant list as a silent event; display names
    are treated as untrusted labels.
- **Meetings.** A Google Meet plugin (Teams and Zoom share its engine) joins
  a meeting through a managed Chrome or Twilio and talks back, or only takes
  notes. It does not share a screen either.
- **Telegram:** voice notes and video notes, no calls.

So both did voice in Discord voice channels, Hermes with plain speech-to-text
and text-to-speech, OpenClaw with a realtime voice model in front. Neither
shares a screen into Discord or calls on Telegram.

## 2. What the platforms allow a bot

| Want | Discord bot | Telegram bot |
|---|---|---|
| Speak and listen in real time | Yes, in a voice channel. Receiving audio works in practice (both projects do it); voice is DAVE-encrypted | No. A Bot API bot cannot join a voice chat or a call; projects that do it log in a second, user account through MTProto (pytgcalls) |
| Share a screen | No. Go Live has no bot API; the projects that stream are selfbots (automated user accounts), which Discord's terms forbid | No |
| Voice messages in and out | Yes | Yes (Opus/OGG voice notes) |

Sources: Discord's [Go Live and Screen Share](https://support.discord.com/hc/articles/360040816151)
article and the community request
[Adding screenshare to the Bot API](https://support.discord.com/hc/en-us/community/posts/1500001225281-Adding-screenshare-to-the-Bot-API);
the selfbot experiment [Discord-video-stream](https://awesome.ecosyste.ms/projects/github.com%2FDiscord-RE%2FDiscord-video-stream);
for Telegram, [py-tgcalls](https://pypi.org/project/py-tgcalls/),
[MarshalX/tgcalls](https://github.com/MarshalX/tgcalls) and
[tgvc-userbot](https://github.com/SonaliBendre/tgvc-userbot). No primary
Telegram or Discord document was found that says outright "bots cannot";
the conclusion rests on the missing APIs and on how every project that does
it works around them.

## 3. What fits onerig

onerig stays one lightweight binary with no daemon, holds no credentials
beyond the bot tokens, and makes no extra model calls in its core. Within
that:

1. **Telegram voice messages (a step of its own, before Discord).** The
   owner sends a voice message; onerig fetches it (`getFile`), turns it into
   text, and handles the text exactly like a typed message in that chat or
   topic, showing the transcript first so a wrong word is caught before it
   becomes a prompt. A spoken reply, if wanted, is a short summary sent with
   `sendVoice`; plans, diffs and code stay text. This is the cheapest way to
   talk to onerig by voice and needs no new connection.
2. **A voice channel per session on Discord (part of 26e).** When the bot
   makes a session's text channel under the private "onerig" category, it
   can make a voice channel of the same name beside it; the category's
   permission overwrites keep it private. The bot joins when the owner
   enters and leaves when the owner goes (OpenClaw's `whenOccupied`), hears
   only the owner, writes the transcript into the session's text channel,
   and speaks short replies. Speech goes the same way as a typed message, so
   commands, offers and approvals behave the same. Plain speech-to-text and
   text-to-speech first (Hermes's way); a realtime voice model in front
   (OpenClaw's way) is a later choice with its own cost and key.
3. **The screen, without Discord.** Bots cannot share a screen, so the
   owner watches through onerig's own web page (step 26b, over Tailscale) on
   the phone while talking in the voice channel; the bot posts the page's
   link in the voice channel's chat when it joins. Short snapshots (the
   panel's lines, `git diff --stat`) in the text channel cover the rest. A
   full desktop view (VNC, as Hermes's Bot Screen) is outside onerig.

Not taken:

- Screen sharing through a selfbot: against Discord's terms, and the
  owner's account is what gets banned.
- Telegram calls through a user account: a second account, its API id and
  hash and a logged-in MTProto session, which is a credential onerig would
  hold.
- A realtime voice model in onerig's core: extra model calls and a provider
  key; if ever, opt-in and outside the core.

## 4. Costs and risks

- **Discord voice is the heavy part.** UDP voice transport, Opus, and DAVE
  (end-to-end encryption on top of the transport) all have to work before a
  word is heard. In Rust, `songbird` (serenity's voice library) is the
  obvious candidate; whether it supports DAVE and receiving audio today was
  not checked for this note. It may belong behind a cargo feature or in a
  companion binary, as `onerig-gateway` is, rather than in every build.
- **Speech-to-text needs a model or a key.** A local model is large
  (Hermes's default Faster-Whisper `base` is about 150 MB) and onerig would
  not ship one; a cloud service needs a key. A configured command (an argv
  that takes an audio file and prints text, as the `command` harness takes a
  prompt) keeps both out of onerig.
- **Spoken replies must be short.** Reading code or a plan aloud is useless;
  the text channel keeps the full reply.
- **Other people in a channel.** Only the owner's speech is handled, as both
  projects do with their allowlists; the private category already keeps
  others out.

## 5. Open questions for the owner

1. Speech-to-text: a command onerig runs (local whisper or anything else),
   or a provider key onerig calls itself?
2. Spoken replies at all, or voice in and text out?
3. Discord voice in the main binary, behind a cargo feature, or in a
   companion binary?
4. Telegram voice messages as their own step now, before 26e?
