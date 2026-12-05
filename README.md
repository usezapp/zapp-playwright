# @zapp/playwright

Prove changes with Zapp. A Playwright test, or a coding agent driving a real browser, leaves a Zapp report: video,
steps, assertions (pass or fail), console and network on one timeline, and a link a reviewer can open.

Two ways in:

- **Agents (MCP):** Claude Code, Cursor, Codex and others drive a local Chromium through MCP tools and finish with a
  report link. You sign in once with your normal Zapp account.
- **Playwright tests (reporter):** run a spec in CI or locally; each test uploads and prints one line.

Requires Node 20+, `@playwright/test` 1.59 or newer (the Screencast API) and a Chromium install
(`npx playwright install chromium`).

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
