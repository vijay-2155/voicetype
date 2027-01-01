# VoiceType

Talk to your Linux computer. Hold **Ctrl**, speak, and let go: your words are typed into whatever window you're using. Say "open VLC", "play Ramayana in downloads" or "ask Claude to fix the login error in tele-crm", and it does that instead.

- **One key.** Hold Ctrl to talk. Normal shortcuts like Ctrl+C still work.
- **Small and private.** Speech is recognised on your own computer by Telegram's [TinyASR](https://huggingface.co/TelegramMessenger/TinyASR). It's a 110 MB download and needs no graphics card. Audio never leaves your machine. Text only does if you set up an AI service.
- **English, Telugu and Hindi.** Pick one from the tray, or say "switch to Telugu". You can add other languages, including Tamil, Kannada, Malayalam and Bengali.
- **Gives work to Claude Code.** Name a project and a task, and a terminal opens with Claude Code working on it in a separate git worktree.
- **Writes for the app you're in.** "Write an email to Priya saying…" gives an email in Gmail and a short message in WhatsApp. This part is optional and uses an AI service you choose.
- **Fixes what it misheard.** With the same AI service, "Warpen Fire Park" becomes "open Firefox". Without one, you get the plain transcript.
- **Your names, spelled right.** Add names and brands to a words list.
- **Tray icon and history.** Every dictation is saved locally, so you can search it, copy it or type it again.

## Requirements

- A **Wayland** desktop with layer-shell support: KDE Plasma, Sway, Hyprland and others. GNOME doesn't support layer-shell, so the popup won't show there, but typing still works.
- **PipeWire** for audio.
- **ydotool** for typing, and permission to use the keyboard devices. The installer tells you how to set this up.
- **Rust** (cargo) to build it.
- Optional: [Claude Code](https://claude.com/claude-code) for tasks.
- Optional: [Ollama](https://ollama.com) and a graphics card with about 3 GB free, to [listen with Gemma too](#listening-with-gemma-too).

## Install

```bash
git clone https://github.com/Vijay-2155/voicetype.git
cd voicetype
./install.sh
```

The installer:

1. builds the app;
2. installs it to `~/.local/bin/voicetype`;
3. downloads the speech models to `~/.local/share/voicetype/models` (skip with `--no-model`);
4. sets up the background service (systemd user service);
5. shows the one command that lets VoiceType see the Ctrl key.

**About that permission:** Linux desktops can't use Ctrl alone as a shortcut, so VoiceType has to read the keyboard directly. Recording starts when Ctrl goes down, so your first word isn't cut off, and is thrown away if it was only a shortcut. Your microphone light may blink when you use Ctrl. VoiceType only looks at whether Ctrl is held and whether another key or button is pressed with it. But the permission applies to your user, so any other program you run could read your keystrokes too. If you don't want that, skip the command and bind a desktop shortcut to `~/.local/bin/voicetype toggle`.

To update, run `git pull && ./install.sh` again.

To uninstall, run `./uninstall.sh`. Add `--purge` to also delete the models, history and settings. To take back the keyboard permission, run `sudo rm /etc/udev/rules.d/70-voicetype.rules` and restart.

## Use

1. Click where you want the text.
2. Hold **Ctrl** and speak.
3. Let go.

To throw a recording away, press any other key while still holding Ctrl.

### Things you can say

| Say | What happens |
|---|---|
| "Open VLC", "launch Brave" | Opens the app |
| "Play Ramayana in downloads using VLC", "open VLC and play …" | Plays the newest matching file from Downloads, Videos, Music or Desktop |
| "Ask Claude to fix the login error in tele-crm" | Starts Claude Code on that project |
| "Open Claude Code" | Starts Claude Code in a new empty project (`~/dev/new-project`) |
| "Ask Claude to build a todo app" | The same, and starts the task |
| "Open Claude Code and fix this in tele-crm" | The same, and sends the text you last copied, such as an error |
| "Switch to Telugu", "switch to Hindi", "switch to English" | Changes the language you type in, until you change it again |
| "Write an email to Priya saying…", "draft a message…" | Writes it for the app you're in |
| "Reply that Friday works" | Writes a reply to the text you have selected |
| Anything else | Types it |

A sentence is only a command if it names an app, file or project that exists on your computer. "Open the discussion with Sam" is just typed. Commands are in English, and work whichever language you have chosen.

Before starting Claude Code or typing text an AI wrote, the popup shows it for 3 seconds. Tap **Ctrl** to stop it. To see what a sentence would do without doing it, run `voicetype try "open vlc"`.

### Claude Code tasks

Projects are the folders in `~/dev`. To use another folder, change `"projects"` in `~/.config/voicetype/settings.json`. If you give a task without naming a project, VoiceType uses the one in the title of your current window, or a new empty project. For work on existing code, like "fix the login error", it asks you to name the project instead.

Claude Code runs in auto mode in a new worktree, so your uncommitted changes aren't touched (and it can't see them). Projects without git have no worktree, so there it works on your files directly. The first time you use a project, run `claude` in it once and accept the trust question.

### Writing and fixing with AI

Create `~/.config/voicetype/ai.json` and keep it private with `chmod 600`. Any OpenAI-compatible service works. Amazon Bedrock:

```json
{"url": "https://bedrock-runtime.ap-south-1.amazonaws.com/openai/v1/chat/completions", "model": "openai.gpt-oss-120b-1:0", "key": "your Bedrock API key", "reasoning_effort": "low"}
```

Ollama, on your own computer:

```json
{"url": "http://localhost:11434/v1/chat/completions", "model": "the model you pulled"}
```

Once this file exists, **the text of everything you dictate is sent to that service** to fix misheard words, along with your app names, project folder names and words list. Sentences that are already clear commands are not sent for fixing. This adds about half a second. If the service doesn't answer in 4 seconds, VoiceType types the uncorrected text. To keep AI writing but not this, add `"fix": false`.

For "write", "draft", "compose" and "reply" sentences, the title of your current window is sent too, and your selected text if you say "reply" or "this". Read long text before you use it: asked for a long post, the model can add details you never said.

**Tray menu:** start or stop dictation, language (English / Telugu / Hindi / Detect), *Listen with Gemma too*, microphone, auto-stop after a pause (only when you start it with `toggle` or the tray), your last 10 dictations (click to copy), *Type last again*, *Edit words and names…*, and *History…*.

**Commands:**

```bash
voicetype toggle [auto|en|te]   # start or stop dictation
voicetype stop                  # stop and type now
voicetype cancel                # stop and throw the clip away
voicetype status                # recording / busy / idle
voicetype mode auto|en|te       # language
voicetype gemma on|off          # listen with Gemma too
voicetype autostop 2            # seconds of silence before it types (0 = off)
voicetype try "open vlc"         # show what a sentence would do
voicetype history               # open the history window
voicetype file [auto|en|te] clip.ogg …   # transcribe audio files
```

Settings are saved in `~/.config/voicetype/settings.json`. History is saved in `~/.local/share/voicetype/history.jsonl`.

## Names and words

Speech recognition doesn't know your colleagues' names or newer brand names, so "Claude Code" can come out as "Cloud Code". Open **Edit words and names…** from the tray (the file is `~/.config/voicetype/words.txt`) and add one name per line:

```
Claude Code
Anthropic
Priya Raghunathan
```

The list is used as a spelling hint with each dictation, together with your project and app names (64 in total). Changes apply to your next dictation.

If a word still comes out wrong, add a fix rule. It replaces whole words, ignoring upper and lower case:

```
cloud code => Claude Code
priya raghu nathan => Priya Raghunathan
```

The live preview skips the hints to stay fast, so a name can look wrong while you speak and then come out right.

## Languages

English, Telugu and Hindi are installed. To add another to **Detect**, find its file in [TinyASR's models](https://huggingface.co/TelegramMessenger/TinyASR/tree/main/models) (the name lists its languages), and unpack it into the models folder:

```bash
cd ~/.local/share/voicetype/models
curl -L https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/bn.tzf.gz | gunzip > bn.tzf
```

Then set `"languages": ["en", "bn"]` in `~/.config/voicetype/settings.json` and run `systemctl --user restart voicetype`.

On 60 recordings per language from the public FLEURS test set, VoiceType got about 7% of English words and 29% of Telugu words wrong, and picked the right language for 119 of 120. Short everyday sentences are usually easier than that test. Mixing Telugu and English in one sentence hasn't been measured.

## Listening with Gemma too

With an AI service set up, VoiceType can have Google's Gemma 4 E2B listen to each English clip as well, and the AI compares both readings. On 80 short Indian English recordings from Common Voice, that got about 10% of words wrong instead of 12%, and 39 or 40 sentences fully right instead of 32. It takes about 0.2 seconds longer.

```bash
ollama pull gemma4:e2b-it-qat   # 4.3 GB
voicetype gemma on              # or tick it in the tray
```

You don't need to keep Ollama running. VoiceType starts it when you hold Ctrl and stops it after 5 minutes without use, which frees about 3 GB of graphics memory. The first clip after a break waits a few seconds for Gemma to load. If Gemma fails or takes longer than 15 seconds, TinyASR is used alone.

Without an AI service, Gemma's text is typed as it is, and it is no better than TinyASR's: on the same recordings it got 13% of words wrong against 11.5%. Telugu and Hindi always use TinyASR, because Gemma did worse there: 33% against 21% of Telugu words wrong and 19% against 12% of Hindi, on 30 FLEURS recordings each.

## Troubleshooting

- **It types nonsense like "So", "The" or "Thank you", or nothing.** Your microphone is probably too loud or picking up hum. Run `wpctl set-volume @DEFAULT_AUDIO_SOURCE@ 0.2`, or try another mic from the tray. The last clip is saved to `/run/user/$UID/voicetype-last.wav`, so you can listen to what it heard.
- **Nothing gets typed.** Check that `ydotool type hello` works in a terminal. If it doesn't, ydotoold isn't running or you can't write to `/dev/uinput`. Re-run `./install.sh` and follow its instructions.
- **Holding Ctrl does nothing.** Check the log below. If it says there is no permission to read the keyboard, run `./install.sh` again and follow its instructions.
- **Logs:** `journalctl --user -u voicetype -f` shows each clip's length, how long it took, and the text.

## How it works

`voicetype daemon` runs as a user service. It keeps the speech models in memory, watches for a held Ctrl key through `/dev/input`, draws the popup as a Wayland layer-shell surface (smithay-client-toolkit + tiny-skia + cosmic-text), shows the tray icon (StatusNotifierItem), and listens on a Unix socket for commands.

Audio comes from `pw-record` at 48 kHz, goes through RNNoise (`nnnoiseless`), and is resampled to 16 kHz and trimmed. TinyASR's language detector picks the language, then its speech model writes the text. Plain ASCII text is typed with `ydotool type`. Other scripts and text with line breaks are pasted through the clipboard, and your previous clipboard is restored afterwards.

The focused window's title comes from KWin or Hyprland. On other desktops, AI writing works without it.

## License

MIT, see [LICENSE](LICENSE). [TinyASR](https://github.com/dkaraush/tinyasr) (in `vendor/tinyasr`) and its models are Apache-2.0. The writing rules in `src/writing.md` are condensed from [humanizer](https://github.com/blader/humanizer) by Siqi Chen (MIT).
