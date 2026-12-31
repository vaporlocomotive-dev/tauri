---
"tauri-cli": patch:bug
"@tauri-apps/cli": patch:bug
---

Fix iOS Xcode `Build Rust Code` build phase failing to find `cargo`, `node`, or package managers (such as NVM, Volta, mise, asdf, fnm, Bun, Deno, pnpm, Yarn, or Homebrew) when Xcode runs with a stripped default `PATH`.
