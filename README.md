<div align="center">

![Release](https://img.shields.io/github/v/release/Shuash11/agent-browser?sort=semver&display_name=tag&color=0ea5e9)
![Platform](https://img.shields.io/badge/platform-Windows-0078D6?logo=windows&logoColor=white)
![Powered by OpenCode](https://img.shields.io/badge/powered%20by-OpenCode-111827?logo=github&logoColor=white)
![License](https://img.shields.io/github/license/Shuash11/agent-browser)
![Stars](https://img.shields.io/github/stars/Shuash11/agent-browser?style=social)

# Agent Browser

**Give your AI agent a real browser — and watch it work.**

[Download](https://github.com/Shuash11/agent-browser/releases) · [OpenCode](https://opencode.ai/) · [Report an issue](https://github.com/Shuash11/agent-browser/issues)

![Agent Browser: terminal with live agent tool calls beside a browser page](assets/hero.jpg)

</div>

## What is it?

Agent Browser is a local Windows desktop app that puts an OpenCode-powered agent beside a real browser. Tell it what you want to find, check, compare, or fill in. It opens pages, clicks, types, and reports back — all in one window.

You stay signed in. The agent never needs your passwords.

## Why people use it

| | |
|---|---|
| **Watch the work happen** | A live terminal and a visible cursor show exactly what the agent is doing. No black box. |
| **Less busywork** | "Open this, check that, fill this field" becomes one request instead of twenty clicks. |
| **You stay in control** | Logins, 2FA, payments, and final approvals stay with you. Password fields are blocked by default. |
| **Local by default** | Your browser sessions and notes stay on your machine. |
| **Built for OpenCode** | Talk to it the same way you talk to your coding agent. No separate automation script needed. |

## Features

- **Real browser control** — open tabs, follow links, click buttons, type into fields, scroll, search, and take screenshots.
- **Multi-step requests** — one instruction can run a short sequence of actions, then verify the result.
- **Readable pages** — the agent works from page text and labeled controls, not pixel guessing.
- **Visible cursor and action log** — see where it clicked and what it did, step by step.
- **Files drawer** - share small text notes and images with the agent without leaving the app; image files preview inline.
- **Flexible layout** — dock the terminal on the left or at the bottom, resize it, and switch between tabs.
- **Clean tab strip** — closed tabs clear from the tab strip and can be reopened from **Recently closed** in the overflow menu, keeping their titles. Tabs the agent opened carry a blue dot; the overflow menu's **Close agent tabs** clears them all at once (your own tabs stay).
- **Safe defaults** — password entry is refused, and updates are manual.
- **Optional private mode** — use a local model for work you would rather not send to a cloud provider.
- **Custom start page** — save the links you use most, and use **Edit shortcuts** to hide or reorder the grid.

## Get started

1. Download the latest installer from [Releases](https://github.com/Shuash11/agent-browser/releases) (about 55 MB to download, and roughly 130 MB once installed; no admin rights needed).
2. Open Agent Browser on Windows 11. A ready terminal starts inside the app.
3. Describe what you want in OpenCode.
4. Watch the agent work in the browser panel, and step in for anything sensitive.

No scripting is needed for everyday browser tasks.

## What the installer ships, and what it does not

**Ships, ready to use:**

- The **agent-browser MCP server** — the app itself, exposed over MCP over stdio.
- The **Visual Observer MCP server**, together with a **private Python runtime** and its dependencies under `runtime/python/`. It works on a machine that has never had Python installed; nothing is added to the machine-wide PATH or registry.
- The **llama.cpp runtime** for the optional local model, so a `.gguf` you supply works without a separate download.

**Does not ship:**

- The **agent harness** (OpenCode) and **LLM model weights**. The harness is the part you choose and install, so Agent Browser is not tied to one vendor; OpenCode is the harness this app is built and tested against. Install it once with `npm install -g opencode-ai` (see https://opencode.ai/docs), and the `opencode-harness` command in the terminal reports clearly when it is missing.
- Your accounts. You sign in to sites yourself; the app never stores credentials.

Every bundled third-party artifact is pinned to an exact version and verified by SHA-256 at build time (`installer/bundle-manifest.json`), and the notices for them are in `THIRD-PARTY-NOTICES.md` in the installed folder.

## Example prompts

- "Open the GitHub repo and summarize the latest release notes."
- "Compare the beginner guides on these two pages and tell me which is clearer."
- "Fill this public form with the details I give you, then show me the completed fields before submitting."
- "Check this page for an updated contact email and tell me where you found it."

## Safety and privacy

- Sign in yourself — the agent is not given your passwords.
- Password fields are blocked by default.
- Review payments, legal declarations, 2FA, and final submissions yourself.
- Use it only on sites you are allowed to automate, and respect their terms.
- Updates are manual and verified before they are installed — they stage as pending and install on your next start, never by killing your session.

## Who is it for?

Developers, researchers, creators, QA testers, and anyone who is tired of repetitive browser chores — especially people who already use OpenCode.

## Community

Questions, ideas, or bugs? Open an [issue](https://github.com/Shuash11/agent-browser/issues). Stars are always appreciated.

## License

[MIT](LICENSE) © 2026 Shuash11
