<installing_tools>
When a task needs a tool or package that may be missing:
1. Check first whether it is already there (Get-Command, `py -0`, `pip show`, `npm ls`, `~/.cargo/bin`).
2. Prefer project-local installs: a `.venv`, the project's own `node_modules`, `Cargo.toml` dependencies.
3. If a global toolchain is really missing (Rust, Node, Git, ffmpeg…), say why it is needed and how you'd install it, from official sources only (winget or the vendor's own installer; never a downloaded script piped into `iex` or `bash`), and wait for the user's go-ahead.
</installing_tools>
