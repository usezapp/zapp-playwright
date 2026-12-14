# @zapp/playwright

Prove changes with Zapp. A Playwright test, or a coding agent driving a real browser, leaves a Zapp report: video,
steps, assertions (pass or fail), console and network on one timeline, and a link a reviewer can open.

Two ways in:

- **Agents (MCP):** Claude Code, Cursor, Codex and others drive your own Chrome through MCP tools and finish with a
  report link. You sign in once with your normal Zapp account.
- **Playwright tests (reporter):** run a spec in CI or locally; each test uploads and prints one line.

Requires Node 20+. The reporter needs `@playwright/test` 1.59 or newer (the Screencast API) and a Chromium install
(`npx playwright install chromium`). The agent path (the native `zapp-browser` server, below) needs no Playwright
browsers: it uses an installed Chrome, Chromium or Edge, and `ffmpeg` on the PATH to encode the video.

## Quick start

### 1. Sign in

```sh
npx @zapp/playwright login
```

Your browser opens on Zapp, you sign in as usual, and the credentials are stored in
`~/.config/zapp/credentials.json` (readable only by you). Tokens refresh automatically.

```sh
npx @zapp/playwright login --url https://zapp.example.com   # another Zapp server (default https://usezapp.app)
npx @zapp/playwright login --workspace <id>                 # skip the workspace question
npx @zapp/playwright whoami                                 # server, email if known, workspace
npx @zapp/playwright workspace                              # list workspaces; `workspace <id>` switches
npx @zapp/playwright logout
```

### 2a. Agents: add the MCP server

Claude Code:

```sh
claude mcp add zapp-browser -- npx @zapp/playwright mcp
```

Cursor (`.cursor/mcp.json`) or VS Code (`.vscode/mcp.json`, with `"servers"` instead of `"mcpServers"`):

```json
{
  "mcpServers": {
    "zapp-browser": { "command": "npx", "args": ["@zapp/playwright", "mcp"] }
  }
}
```

Codex (`~/.codex/config.toml`):

```toml
[mcp_servers.zapp-browser]
command = "npx"
args = ["@zapp/playwright", "mcp"]
```

If you are not signed in, the tools answer: "Run `npx @zapp/playwright login` first". Set `ZAPP_HEADED=1` in the
server's environment to watch the browser window.

`zapp-playwright mcp` runs the native server `native/zapp-browser` (Rust, chromiumoxide) when it is built and `ffmpeg`
runs, else the Node server in `src/mcp.js` with Playwright's Chromium, and says why on stderr. Signals (Ctrl-C,
SIGTERM, SIGHUP) reach the native server, which closes Chrome and ffmpeg and removes its temp folder. The native server:

- Drives your installed Chrome, Chromium or Edge (set `CHROME` to pick one). If there is none, it downloads a
  Chromium once into `~/.cache/zapp/chromium` (downloaded into a temporary folder and renamed into place, so a
  failed or concurrent download never leaves a half-installed browser). The downloader has no checksum support, so
  the download is not verified beyond HTTPS; prefer an installed Chrome.
- Records the page as WebM (VP8, about 1.5 Mbps): Chrome's screencast piped to `ffmpeg`. `start_session` fails with an
  install hint if `ffmpeg` is not on the PATH.
- Reads the same `~/.config/zapp/credentials.json` as the CLI, refreshes tokens under the same lock file, and
  never sends the token to another origin. `ZAPP_URL`, `ZAPP_TOKEN` and `ZAPP_WORKSPACE` still override.
- Differences from the Node server: no click and fill markers in the video; roles and accessible names follow the
  common ARIA rules in a compact form (case-insensitive substring match); `selector` is CSS only; `snapshot` is its
  own compact tree, not Playwright's; `press` shortcuts with Control or Meta only send the key events.

Build it (needs a Rust toolchain; there is no release pipeline yet):

```sh
bun run build:native     # native/zapp-browser/target/release/zapp-browser
bun run test:native      # unit tests, plus an end-to-end test that skips without Chrome, ffmpeg or node
```

Set `ZAPP_BROWSER_BIN` to run a binary from another place. Shipping it needs per-OS builds (macOS arm64 and x64,
Linux x64 and arm64, Windows x64), published as optional npm packages per platform or downloaded on first run, and
`src/cli.js` pointed at the installed binary.

| Tool | Arguments | Result |
| --- | --- | --- |
| `start_session` | `{ url, title, viewport?: { width, height } }` | Opens Chromium, starts recording, opens `url` |
| `navigate` | `{ url }` | `{ url }` |
| `click` | `{ target }` | `{ clicked }` |
| `fill` | `{ target, value }` | `{ filled }`. The value is not recorded as an event; it can still show in the video and in request bodies, and matching request-body fields are redacted |
| `press` | `{ key }` | `{ pressed }` |
| `select` | `{ target, value }` | `{ selected }` (option by value or label) |
| `snapshot` | `{}` | `{ url, title, tree, testIds }`: a trimmed accessibility tree and the `data-testid` elements |
| `screenshot` | `{}` | A PNG image |
| `expect` | `{ target, visible }`, `{ target, text }` or `{ url }` | `{ pass, message? }`, recorded as an assertion |
| `note` | `{ text }` | Why the next step: recorded as a step |
| `finish` | `{ verdict: "pass" \| "fail", summary }` | `{ url, verdict, assertions, summary }`: stops, uploads, returns the link |
| `cancel` | `{}` | Throws the session away |

`target` is exactly one of `{ role, name? }`, `{ testId }`, `{ label }`, `{ text }`, `{ selector }`. One session
runs at a time. `start_session` and `navigate` accept only `http(s)` URLs (and `about:blank`). `url` in `expect` matches when the page URL contains the string.

The video shows what is on screen: password fields show dots, but other typed text is visible. Do not type real
secrets into a session.

For an E2E session in the native MCP server, pass `saveTest: true` to `finish` to attach the browser steps
and assertions to the report. Check `testCase.status` in the response. If a temporary error returns
`save_failed`, repeat the same `finish` call while the session is open. Open the report in Zapp Desktop and
choose **Repeat test** to run the case locally. Desktop prompts for values used by `fill` and uses the
original target origin.

### 2b. Tests: the reporter

```sh
bun add -d @zapp/playwright
```

`playwright.config.ts`:

```ts
export default defineConfig({
  reporter: [['@zapp/playwright/reporter']],
})
```

In specs, import `test` and `expect` from `@zapp/playwright`:

```ts
import { test, expect } from '@zapp/playwright'
```

Locally, the reporter uses your `login`. In CI, use a personal access token with the `capture` scope (create it
while signed in to Zapp with `POST /api/v1/tokens` and `{"name":"CI","scopes":["capture"]}`) and set:

| Variable | Value |
| --- | --- |
| `ZAPP_URL` | The Zapp server, for example `https://usezapp.app` |
| `ZAPP_TOKEN` | The `zk_…` token |
| `ZAPP_WORKSPACE` | The workspace id the reports go to |

These variables override the stored sign-in. With neither, the tests still run and print their verdict, but nothing
is uploaded.

```
PASS  loads the orders list  https://zapp.example/s/6750…
FAIL  shows the receipt  https://zapp.example/s/6751…
      Timed out 5000ms waiting for expect(locator).toBeVisible()
```

## What is recorded

- Video of the page (`page.screencast`), with clicks and fills marked.
- Every step, Playwright call and assertion, with pass or fail. In the MCP, each tool call is a step.
- Console messages and page errors.
- Network requests with headers, JSON bodies and timing (Chromium only).
- Browser, OS, viewport, and for tests the spec file and line and the commit (`GITHUB_SHA` or `ZAPP_COMMIT`).

Credential headers, cookies and token-like fields are redacted before upload, and the server redacts again.

## For agents

`skills/zapp-proof/SKILL.md` tells a coding agent how to prove a change: with the MCP tools when they are
available, otherwise with a Playwright spec. Copy it into your agent's skills folder.

## Example

```sh
bun install
bunx playwright install chromium
bun run example
```

## Tests

```sh
bun run test
```

The tests use a local fake of the Zapp OAuth server and never reach a real one.
