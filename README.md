<p align="center">
  <img src="assets/orchid.svg" width="96" alt="Orchid">
</p>

<h1 align="center">Orchid</h1>

<p align="center">
  <b>Your own AI workbench, running on your PC.</b><br>
  Local models on any GPU, cloud models when you want them,<br>
  and an agent that shows you every change before it makes it.
</p>

<p align="center">
  <img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-3B82F6">
  <img alt="Windows 10/11" src="https://img.shields.io/badge/Windows-10%20%7C%2011-3B82F6">
  <img alt="Linux and macOS in the browser (beta)" src="https://img.shields.io/badge/Linux%20%26%20macOS-browser%20beta-8B92A5">
  <img alt="Rust and React" src="https://img.shields.io/badge/Rust%20%2B%20React-one%20binary-8B92A5">
</p>

<p align="center">
  <img src="assets/screenshots/03-agent-turn.png" alt="Orchid building a web page: thinking, a task list, the file it wrote, and a live preview" width="900">
</p>

---

## What it is

Orchid runs a model on your machine through [`llama.cpp`](https://github.com/ggml-org/llama.cpp) and gives it a proper workbench: a chat, a folder of files, a task list, a diff of everything it changed, and Undo. It is one native binary (`orchid.exe`, written in Rust) with the React UI built in, in its own window.

It is **local first**. Nothing leaves your PC unless you pick a cloud model, and even then each chat asks once before its first message goes out. An **Offline** switch turns every network feature off at once.

## What it can do

- **Runs any `llama.cpp` build.** Vulkan, CUDA, ROCm, SYCL, Metal or plain CPU: put the build in a folder and Orchid finds it, lists its GPUs and picks the one with the most free memory (or the one you choose).
- **Cloud models when you want them.** Any OpenAI-compatible provider, Gemini included. Keys live in Windows Credential Manager, never in a config file.
- **An agent that works on files.** It reads, searches, writes, edits, moves and deletes in the chat's own `files/` folder or in a project folder you link, respecting `.gitignore`. It can run Python and PowerShell, keep a dev server running in the background, search the web and read pages.
- **You stay in charge.** Every kind of tool is *off*, *ask* or *auto*. Writes show their diff before you approve them. Plan mode lets the model plan without touching anything.
- **Real Undo.** Every change is checkpointed: undo one file, a whole turn, or rewind the chat, and redo if you change your mind. Byte for byte.
- **Sub-agents.** The model can hand a focused task to another model (say, a fast cloud model for research) and keep going.
- **Made for small models too.** Thinking budgets, a loop guard that stops a model repeating itself, a context meter, compaction, and a live *Reading → Thinking → Writing* line, so a slow first token is explained.
- **Nice to live in.** Queue messages while it answers (`Enter`) or interrupt it (`Ctrl+Enter`), a command palette (`Ctrl+K`), a terminal in the chat's folder, HTML artifacts you can preview full size, Markdown and math everywhere, and Windows notifications when an answer is ready.

## A look around

| | |
| :-: | :-: |
| <img src="assets/screenshots/01-welcome.png" alt="The welcome screen" width="440"> | <img src="assets/screenshots/02-approval.png" alt="A write waiting for approval, with its diff" width="440"> |
| A quiet start | Writes wait for your OK, with the diff |
| <img src="assets/screenshots/04-models.png" alt="The model picker with local and cloud models" width="440"> | <img src="assets/screenshots/05-engine.png" alt="Settings: engines, devices and which download to get" width="440"> |
| Local and cloud models side by side | Pick the engine and GPU, with a download guide |

## Getting started

**Download:** grab the latest zip from [Releases](https://github.com/meow-dot-py/Orchid/releases), unzip it where you have room for models, and follow `START-HERE.txt` inside (add a llama.cpp build and a model, or just a cloud provider). Windows 10/11, x64.

**Or build it yourself.** You need: Rust (`x86_64-pc-windows-msvc`), the Visual Studio C++ Build Tools with the Windows SDK, Node.js, and the WebView2 runtime (already on Windows 11).

**1. Build it into a Home folder.** Orchid lives in a folder of its own, outside the repo:

```powershell
.\scripts\deploy.ps1 -Home ..\Orchid-Home
```

```text
Orchid-Home\
├── orchid.exe
├── engine\<name>\  one llama.cpp build per folder, e.g. vulkan\ or cuda\
├── models\         GGUF weights
├── Profile\        settings, models, presets (made on first run)
└── Sessions\       one readable folder per chat
```

The script also adds Orchid to the Start menu. Run it again any time to update: your chats, models and settings are never touched.

**2. Get a `llama.cpp` build** from its [releases page](https://github.com/ggml-org/llama.cpp/releases) and unzip it into `engine\<name>\`:

| Your GPU | Download |
| :-- | :-- |
| NVIDIA | `…-bin-win-cuda-<version>-x64.zip`, plus the matching `cudart-…` zip in the same folder |
| AMD | `…-bin-win-vulkan-x64.zip` (a ROCm/HIP build can be faster on supported cards) |
| Intel | `…-bin-win-vulkan-x64.zip` or `…-bin-win-sycl-x64.zip` |
| No GPU | `…-bin-win-cpu-x64.zip` (any build can also run on the CPU) |

**3. Add a model.** Put a GGUF file in `models\`, open **Settings → Models** and scan. Orchid recognizes common model families and fills in sensible settings.

**4. Start `orchid.exe`** and say hi.

On Linux and macOS, Orchid builds without its own window and opens in your browser instead (beta).

## Privacy

- Chats, files and settings stay in your Home folder, as plain readable files.
- Cloud requests happen only with a cloud model selected, after you confirm once per chat, and never in Offline mode.
- API keys go to Windows Credential Manager, and the API never sends them back.
- Disposable data (the WebView2 profile, temporary scripts, logs) lives in `%LOCALAPPDATA%\Orchid`.

## Development

```powershell
cargo test                     # Rust: API, agent, tools, storage (with a mock model, no GPU)
cargo clippy --all-targets
cd frontend; npm run test:e2e  # UI tests in Microsoft Edge against a mock server
cd frontend; npm run screens   # regenerate the screenshots in this README
```

A cargo build run from `target\` uses `.dev\home` and `.dev\runtime` inside the repo (git-ignored), unless `ORCHID_HOME` points somewhere else. Live checks against a real Home and GPU are ignored tests in `tests\live_*.rs`; run them with `-- --ignored`.

## Where it's going

Next up: a headless server mode with sign-in, **Keiki** (Orchid on a portable drive that leaves no trace on the PC), a phone app, and **Spore** (offline models on the phone).

## License

MIT. See [LICENSE](LICENSE).
