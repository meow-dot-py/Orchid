# Changelog

## Unreleased

**New**
- **Skills:** folders of instructions the model loads when a task calls for one, in the same format as Claude Code and Antigravity, so your existing skills work as they are. Yours live in `Profile/skills/`; Settings → Skills lists them, switches each on or off, makes new ones, and can also use the skills of Claude Code, Antigravity or any folder you add (off until you turn it on). Type `/skill-name` to use one directly. A skill grants no permissions: any command it mentions still asks.
- **The model can ask you:** a card with up to four multiple-choice questions, your own answer if none fits, or Skip. The chat waits for you, like an approval. Turn it off with *Ask you questions* in the permissions.
- **Always-allowed commands:** Settings → Permissions keeps a list of commands, like `git status` or `cargo test`, that run without asking while PowerShell is on *ask*. Add one from an approval card with **Always allow** (the box suggests the command's start; you can edit it), or from the list's suggestions. Each entry belongs to the linked folder it was added in, or to *Everywhere*. A command still asks if it chains anything, is quoted, or holds anything beyond plain text (PowerShell runs code hidden in parentheses or `$variables`), uses an option that writes files or runs programs (`--output`, `-c`), points outside the workspace, or installs or downloads. Shells, interpreters (`python -c`) and script runners (`npm run`) can't be listed. A command run this way says *Allowed by your list* on its card. Allowing a test or build command runs the project's own code, including files the agent wrote.

- **Servers on this PC as providers:** Ollama, LM Studio, another `llama-server` and the like. Mark a provider *Runs on this PC* (loopback addresses only): no key needed, no cloud confirmation, keeps working with Offline on, shown as *Local (external)*. **Detect local servers** in Settings → Providers finds them.
- **Models fit your GPU by default:** with a llama.cpp build that has `--fit`, a model without its own GPU layers setting loads with as many layers on the GPU as fit, the rest on the CPU, instead of overflowing into shared memory. Settings → Engine → *Fit models to memory*; Settings → Models → *GPU layers* pins it per model.
- **A model that fails to load says why:** not enough GPU memory, an engine too old for the model, missing engine files, a damaged model file. Each comes with one-click fixes (*Let llama.cpp fit it*, *Lower the context*, *Run on CPU*, *Update the engine*) and **Retry**, in the chat and in Settings → Engine.

- **Know before you load:** Orchid reads each model file's header itself (architecture, layers, experts, native context, size; a damaged file says so), and scanning a models folder uses it instead of guessing from file names. Settings → Models shows whether a local model fits: *Fits in VRAM*, *Partly on CPU*, *CPU only*, *Too large* or *Fit unknown*, with the reason; the composer's model list shows the same badge.
- **Benchmark** in Settings → Models: tokens per second on a short fixed prompt, saved with the model.
- RAM readout on Linux and macOS.

- **Vision belongs to the model:** cloud models that see images get them with every message, with no switch (*Sees images* in Settings → Models, filled in from the provider's model list when it says); a model that can't see images is told so instead of getting an error. Local models with a projector load it *Always* or *When needed*, per model or from Settings → Engine (default *Always*); `/vision` still turns it off or on for one chat.

- **Downloads, only when you ask:** Settings → Engine → *Check for a build* downloads the official llama.cpp build for your GPU (Windows); Settings → Models → *Download* finds a model on Hugging Face, shows whether it fits before downloading, and adds it with its vision projector. A starter list suggests models for your GPU. Downloads resume, are checked against the published SHA-256, run one at a time (Settings → Downloads) and stop when Offline is on.
- **Installs are visible:** a command or Python code that installs software or downloads from the network shows an *Installs / Network* badge on its approval card, and asks even when commands run automatically (Settings → Agent → *Ask before installs and downloads*). The model is told to check first, prefer project-local installs, use official sources and ask; on a Keiki drive, never to install on the host.

- **Effort levels per model:** the picker shows only what each model accepts (Kimi: Low, High, Max), from a built-in list of 47 model families or from the provider's own list; edit or hide them in Settings → Models. Answer length is *Auto* by default: the model stops when it is done.
- **The model knows the date:** each message carries when it was sent, and Orchid is told to look up things that change instead of guessing.
- **Providers that fail for a moment are tried again** (busy, rate limit, lost connection), honouring the wait they ask for. Waits and timeouts are in Settings → Agent, with a separate one for servers on this PC.
- **Gemini can use tools again:** Gemini 3 models failed after their first tool call (*missing a thought_signature*), and two calls made at once could arrive glued together.
- **Reading the web:** long pages come in parts, GitHub files come as plain text, searches can be limited to the last day, week, month or year, and errors say what went wrong.
- **Sub-agents** look before they read, say why they stopped, and their cards fold when done and show the rounds used and files opened.
- **Orchid says when it disagrees** instead of agreeing to please.

- **Incognito chats:** a chat Orchid doesn't keep. Open one with the mask button beside *New Chat* or `Ctrl+Shift+N`. It stays out of search, recaps and the palette, and its messages, files and undo history are deleted when you close it or quit Orchid. **Keep this chat** turns it into a normal one. Changes in a linked folder stay, and it hides nothing from a cloud provider or from the programs a chat runs.
- **Private files ask first:** before a cloud model gets the text of a file that git ignores, or one named like a secret (`.env`, keys), a card says which file, why and which provider would get it, also with permissions on *auto*. You can allow it for the whole chat. Searches for a cloud model skip such files and say so. Local models read everything as before. It checks the files that tools open and the names in a command, so a script that opens one by itself isn't caught. Settings → Agent → *Ask before a cloud model sees a private file* turns it off.
- **Hooks:** rules of yours that Orchid applies by itself: before a tool runs, after it, when an answer ends, or when a chat starts. A hook can block a call with your reason (close a folder, no force push) or run a command of yours (format a file after each edit, run the tests and send the model back if they fail). Settings → Hooks has examples to start from. A hook never approves anything: permissions and cards still apply. In incognito chats, hooks that run a command stay off unless you allow them there.
- **MCP servers:** connect programs on this PC or addresses on the web that give the model more tools, such as GitHub, Blender or a database. Add one in Settings → MCP servers with a form or by pasting its usual JSON, and look at its tools before you save. Each server is *off*, *ask* or *auto* per chat, and single tools can be stricter. The card shows whether a call stays on this PC or where it goes. If a tool's description changes later, it waits until you accept it again. Keys live in Windows Credential Manager, not in the settings file. A server with many tools sends the model only a short list, so it doesn't fill the context.

- **Commands can keep running in the background:** a dev server, a watcher or a long build goes on while the model works, and after its answer. The model reads the output, waits for news, and stops it. A chip in the top bar shows what runs, with its output and a **Stop** button. The approval card says that a command will keep running, and an always-allowed one still asks unless you tick *also in the background*. Everything ends with its chat or with Orchid. How many, and for how long: Settings → Agent.
- **A terminal in the chat's folder:** Ctrl+` opens a panel with your own shell (PowerShell, Git Bash, the command prompt or any program: Settings → Terminal). It is yours: the model neither sees it nor types in it. **Send to chat** puts a selection in the message box and sends nothing. Only on the PC that runs Orchid.

- **Your settings file holds only what you changed.** `config.json` used to copy every default, so later improvements to them never reached you. Orchid cleans up the old file once (kept as `config.json.bak`). Instructions, presets, commands, greetings and model families you never edited follow Orchid's too; edited ones are never touched.

**Fixed**
- **Undo no longer deletes files that were there before the answer.** It could, when the model edited a file after running a command and the file is ignored by git or in a folder like `target` or `node_modules`, and when a command only changed the capitals of a name. A file that another program holds open when an answer ends no longer counts as deleted.
- **An answer goes on after a reload.** A page opened, reloaded or reconnected in the middle of an answer now shows it from its beginning and follows it, with **Stop** and any card that waits. The same in a second window, and in a chat that something else started. Several chats with cloud models can answer at the same time; before, the page let only one.
- Editing and resending a message, or asking again, no longer touches the chat while another one has the engine.
- **Stop** or `Ctrl+Enter` right after sending did nothing, and stopping while a model was loading lost the message.
- **Settings saved close together all stick:** two quick changes, or one made while an approval card's *Always allow* saved its entry, could undo each other. Each change now saves only itself, and Settings shows changes made elsewhere, such as *Run on CPU* on a failed load.
- With an image in the chat, answers were cut at 256 tokens.
- An answer the model sent as reasoning (seen with Qwen3.5 after using tools) was shown but forgotten on the next message.
- An answer that mentions `<think>` was cut at that word.
- Effort *Off* now turns thinking off on Claude models that allow it; the others no longer offer it.
- Text in a web page can't pass itself off as instructions by faking the end of the page, and search results are marked as untrusted too.
- A command or sub-agent that runs out of time keeps what it had done so far.
- Number boxes no longer jump to 0 or the minimum while typing, and Esc restores the old value.
- A message sent while Orchid was still loading was lost; now it waits and goes out.
- The vision badge and the context meter follow the selected model.
- @-mentioned images didn't reach cloud models unless the chat's Vision switch was on.
- A first message whose model failed to load no longer wakes the model again for an auto-title.

## 0.1.1 — 2026-12-10

Hardening from a day of real use with local models (Qwen3.5 9B, Inkling 2 Mini), plus Claude.

**New**
- **Claude (Anthropic) as a provider**, through Anthropic's own API: tool use, visible reasoning, prompt caching. Add it in Settings → Providers.
- **Settings → Agent:** every limit and guard of a turn is yours to set: tool rounds (or no limit), the "carry on" nudges, the loop guard and its thresholds, output cleanup, sub-agent limits, tool timeouts. All ship on with the old values.
- **One Orchid per Home:** opening it again brings the window to the front instead of starting a second copy. Different Homes run side by side on their own ports.
- `--no-ui` serves the API only (scripts, tests).

**Fixed**
- Small models writing a fake next turn ("user", a copy of the last message, or tool-call text) no longer show it as the answer; Orchid cuts it and asks for the real one.
- A model that announces a step and stops gets one nudge to do it; a turn that ends with no answer says so.
- Commands no longer run in `C:\Windows\System32` when a chat title has brackets; failed commands that used the wrong path prefix say where they ran.
- A file open in another program: Undo, Redo, Rewind, rename and delete say so and offer **Retry** (never "not found"); undo keeps its progress.
- Never two user messages in a row after a stopped turn, an edit or a rewind (Gemini rejected those).
- Gemini: neutral sampling values are no longer sent.
- "Too big for this model" (e.g. after switching from a cloud model to a small local one) shows the real numbers and offers **Compact & retry**.
- Task-list updates no longer use up the round limit.
- Closing the window can no longer leave a hidden Orchid running.
- The calculator lists its syntax and takes several expressions at once; list and search accept the folder written as `@`, `files` or `.`, and show git-ignored files.

## 0.1.0 — 2026-12-10

First public release.
