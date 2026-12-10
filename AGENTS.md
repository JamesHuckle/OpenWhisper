# OpenWhisper: rules for agents

- **Never install over James's running OpenWhisper a build that lacks work already installed there** (rule [keep-installed-work], 10 Dec 2026). Install only with `./scripts/install-mac.sh` from committed code that contains the installed build's commit: it checks this and refuses otherwise; when it refuses, merge that commit (or `origin/main`) into your branch first. Never copy, delete or re-sign `/Applications/OpenWhisper.app` by hand; a hook refuses it. `--abandon-installed-work` only on James's own words.
- Merge finished, tested work into `main` promptly: an unmerged build James is testing is lost the moment another agent installs from `main`.
- Never quit James's installed OpenWhisper to run a dev build (`tauri dev`) while he is using it without telling him; restart the installed app when done.
