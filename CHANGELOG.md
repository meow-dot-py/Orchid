# Changelog

## Unreleased

**New**
- **Servers on this PC as providers:** Ollama, LM Studio, another `llama-server` and the like. Mark a provider *Runs on this PC* (loopback addresses only): no key needed, no cloud confirmation, keeps working with Offline on, shown as *Local (external)*. **Detect local servers** in Settings → Providers finds them.
- **Models fit your GPU by default:** with a llama.cpp build that has `--fit`, a model without its own GPU layers setting loads with as many layers on the GPU as fit, the rest on the CPU, instead of overflowing into shared memory. Settings → Engine → *Fit models to memory*; Settings → Models → *GPU layers* pins it per model.
- **A model that fails to load says why:** not enough GPU memory, an engine too old for the model, missing engine files, a damaged model file. Each comes with one-click fixes (*Let llama.cpp fit it*, *Lower the context*, *Run on CPU*, *Update the engine*) and **Retry**, in the chat and in Settings → Engine.

- **Know before you load:** Orchid reads each model file's header itself (architecture, layers, experts, native context, size; a damaged file says so), and scanning a models folder uses it instead of guessing from file names. Settings → Models shows whether a local model fits: *Fits in VRAM*, *Partly on CPU*, *CPU only*, *Too large* or *Fit unknown*, with the reason; the composer's model list shows the same badge.
- **Benchmark** in Settings → Models: tokens per second on a short fixed prompt, saved with the model.
- RAM readout on Linux and macOS.

- **Vision belongs to the model:** cloud models that see images get them with every message, with no switch (*Sees images* in Settings → Models, filled in from the provider's model list when it says); a model that can't see images is told so instead of getting an error. Local models with a projector load it *Always* or *When needed*, per model or from Settings → Engine (default *Always*); `/vision` still turns it off or on for one chat.

- **Downloads, only when you ask:** Settings → Engine → *Check for a build* downloads the official llama.cpp build for your GPU (Windows); Settings → Models → *Download* finds a model on Hugging Face, shows whether it fits before downloading, and adds it with its vision projector. A starter list suggests models for your GPU. Downloads resume, are checked against the published SHA-256, run one at a time (Settings → Downloads) and stop when Offline is on.
- **Installs are visible:** a command or Python code that installs software or downloads from the network shows an *Installs / Network* badge on its approval card, and asks even when commands run automatically (Settings → Agent → *Ask before installs and downloads*). The model is told to check first, prefer project-local installs, use official sources and ask; on a Keiki drive, never to install on the host.

**Fixed**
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
