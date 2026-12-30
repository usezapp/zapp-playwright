# @usezapp/playwright

Prove changes with Zapp. A Playwright test, or a coding agent driving a real browser, leaves a Zapp report: video,
steps, assertions (pass or fail), console and network on one timeline, and a link a reviewer can open.

Two ways in:

- **Agents (MCP):** Claude Code, Cursor, Codex and others drive your own Chrome through MCP tools and finish with a
  report link. You sign in once with your normal Zapp account.
- **Playwright tests (reporter):** run a spec in CI or locally; each test uploads and prints one line.

Requires Node 20+. The reporter needs `@playwright/test` 1.59 or newer (the Screencast API) and a Chromium install
(`bunx playwright install chromium`). The agent path (the native `zapp-browser` server, below) needs no Playwright
browsers: it uses an installed Chrome, Chromium or Edge, and `ffmpeg` on the PATH to encode the video.

`bunx @usezapp/playwright <command>` works without `@playwright/test`: the package depends on `playwright-core` only
(so no second `playwright` binary gets in the way of `bunx`). The Playwright-based MCP server drives the Chrome or Edge
that is installed (like the native server), so no browser is downloaded; for the video it needs Playwright's small
ffmpeg once: `bunx playwright-core install ffmpeg`.

Without Chrome, Chromium or Edge, `start_session` downloads nothing on its own. It answers that the agent must ask you,
and you choose: download Chromium once (the agent then calls `start_session` with `downloadChromium: true`), or use a
browser that is already running with remote debugging, for example Moli at `http://127.0.0.1:9333` (`cdpEndpoint`). Both
servers behave the same. `cdpEndpoint` also works when Chrome is installed; it must point to this machine, and the
session only opens and closes its own tab, never the browser.

## Quick start

### 1. Sign in

```sh
bunx @usezapp/playwright login
```

Your browser opens Zapp's sign-in page. After you sign in, Zapp creates a separate CLI session and returns it through
an ephemeral IPv4 loopback callback bound to `127.0.0.1`; no browser extension is required. The CLI verifies the session
with the server and stores credentials in `~/.config/zapp/credentials.json` (readable only by you). OAuth-issued
credentials refresh automatically; CLI sessions must be signed in again after expiry.

```sh
bunx @usezapp/playwright login --url https://zapp.example.com   # another Zapp server (default https://usezapp.app/app)
bunx @usezapp/playwright login --workspace <id>                 # skip the workspace question
bunx @usezapp/playwright whoami                                 # server, email if known, workspace
bunx @usezapp/playwright workspace                              # list workspaces; `workspace <id>` switches
bunx @usezapp/playwright logout
```

### 2a. Agents: add the MCP server

Claude Code:

```sh
claude mcp add zapp-playwright -- bunx @usezapp/playwright mcp
```

Cursor (`.cursor/mcp.json`) or VS Code (`.vscode/mcp.json`, with `"servers"` instead of `"mcpServers"`):

```json
{
  "mcpServers": {
    "zapp-playwright": { "command": "bunx", "args": ["@usezapp/playwright", "mcp"] }
  }
}
```

Codex (`~/.codex/config.toml`):

```toml
[mcp_servers.zapp-playwright]
command = "bunx"
args = ["@usezapp/playwright", "mcp"]
```

If you are not signed in, the tools answer: "Run `bunx @usezapp/playwright login` first". The agent can also call the
`login` tool (native and Playwright-based server alike): it opens the sign-in page in your browser and stores the sign-in, no terminal needed. Set `ZAPP_HEADED=1` in the
server's environment to watch the browser window.

**Sign in from the agent's MCP screen (Claude Code `/mcp` → "Needs Auth"):** run the server over HTTP once, and add it
as an HTTP server:

```sh
bunx @usezapp/playwright mcp --http            # 127.0.0.1:7357; --port <n>, --url <zapp server> to change
claude mcp add --transport http zapp-playwright http://127.0.0.1:7357/mcp
```

In `/mcp`, choose zapp-playwright and Authenticate: your browser opens Zapp's sign-in, and the agent receives Zapp's
token. Nothing is stored on disk; if you restart the server, authenticate again. The server only answers requests from
this machine, and uses the Playwright-based tools.

`zapp-playwright mcp` runs the native server `native/zapp-browser` (Rust, chromiumoxide) when it is built and `ffmpeg`
runs, else the Node server in `src/mcp.js` with Playwright on your Chrome or Edge, and says why on stderr. Signals (Ctrl-C,
SIGTERM, SIGHUP) reach the native server, which closes Chrome and ffmpeg and removes its temp folder. The native server:

- Drives your installed Chrome, Chromium or Edge (set `CHROME` to pick one). If there is none, it downloads a
  Chromium once into `~/.cache/zapp/chromium` (downloaded into a temporary folder and renamed into place, so a
  failed or concurrent download never leaves a half-installed browser). The downloader has no checksum support, so
  the download is not verified beyond HTTPS; prefer an installed Chrome.
- Records the page as WebM (VP8, about 1.5 Mbps): Chrome's screencast piped to `ffmpeg`. `start_session` fails with an
  install hint if `ffmpeg` is not on the PATH.
- Reads the same `~/.config/zapp/credentials.json` as the CLI, refreshes tokens under the same lock file, and
  never sends the token to another origin. `ZAPP_URL`, `ZAPP_TOKEN` and `ZAPP_WORKSPACE` still override.
- Differences from the Node server: roles and accessible names follow the common ARIA rules in a compact form
  (case-insensitive substring match); `selector` is CSS only; `snapshot` is its own compact tree, not Playwright's;
  `press` shortcuts with Control or Meta only send the key events.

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
| `start_session` | `{ url, title, viewport?: { width, height }, mode?: "video" \| "guide" }` | Opens Chromium, starts recording (or, with `mode: "guide"`, a step-by-step guide), opens `url` |
| `navigate` | `{ url }` | `{ url }` |
| `click` | `{ target }` | `{ clicked }` |
| `fill` | `{ target, value }` | `{ filled }`. The value is not recorded as an event; it can still show in the video and in request bodies, and matching request-body fields are redacted |
| `press` | `{ key }` | `{ pressed }` |
| `select` | `{ target, value }` | `{ selected }` (option by value or label) |
| `snapshot` | `{}` | `{ url, title, tree, testIds }`: a trimmed accessibility tree and the `data-testid` elements |
| `screenshot` | `{}` | A PNG image |
| `expect` | `{ target, visible }`, `{ target, text }` or `{ url }` | `{ pass, message? }`, recorded as an assertion |
| `note` | `{ text, title? }` | Why the next step: recorded as a step. In a guide, the description (and title) of the next step |
| `finish` | `{ verdict: "pass" \| "fail", summary }` | `{ url, verdict, assertions, summary }`: stops, uploads, returns the link. A guide needs only `summary` and returns `{ url, notesUrl, steps }` |
| `cancel` | `{}` | Throws the session away |
| `get_report` | `{ url }` | Title, description, environment and what went wrong (console errors, failed requests, failed step, last action) |
| `get_actions` | `{ url, limit? }` | The steps and user actions, with their time on the recording and which failed |
| `get_console_logs` | `{ url, level?, search?, limit? }` | Console messages with level and time |
| `get_network_requests` | `{ url, failedOnly?, search?, limit? }` | Requests with id, time, method, status, url |
| `get_network_request` | `{ url, requestId }` | One request with headers and bodies (bodies trimmed to 4000 characters) |
| `get_user_steps` | `{ url }` | What the user did, as readable steps with times (needs a sign-in) |
| `get_report_chapters` | `{ url }` | The timeline split at each navigation and error (needs a sign-in) |
| `list_screens` | `{ url }` | The screen snapshots: time, reason, page url and title (needs a sign-in) |
| `get_screen_at` | `{ url, atMs }` | What was on screen at a time, as a text outline (needs a sign-in) |
| `get_frame` | `{ url, atMs }` | A picture of the recording at a time (video frame, or the screenshot of a screenshot report). Needs `ffmpeg` on this machine; a private report needs a sign-in and a Zapp server that gives agents the recording link |
| `add_comment` | `{ url, body, offsetMs? }` | Comments on the report; the sign-in must allow writing |

These tools read a report from its share link (`https://<host>/app/s/<id>`, with `#share=<token>` for a link-only
report) and need no browser and no recording session. Without a sign-in they read public and link-shared reports. When
you are signed in to the link's own server (`login`), they go through Zapp's `/mcp` endpoint instead, so private
reports you can open work too, and the tools marked "needs a sign-in" are available. The sign-in is never sent to
another server than the one it belongs to. `add_comment` needs a token with the `mcp:write` scope (`ZAPP_TOKEN`); the
interactive `login` asks for read access only.

`target` is exactly one of `{ role, name? }`, `{ testId }`, `{ label }`, `{ text }`, `{ selector }`. One session
runs at a time. `start_session` and `navigate` accept only `http(s)` URLs (and `about:blank`). `url` in `expect` matches when the page URL contains the string.

The video is paced for a person to watch. A cursor moves to each target, typing is drawn letter by letter (the real
`fill` still happens once), `note` is shown as a caption, each `expect` shows its result on the page, and the video
ends with a pass or fail card. This makes each step take a few seconds longer.

`finish` cuts the time when nothing was happening between two tool calls, and moves the event times to match. Time
spent waiting for a page or a request stays, up to 10 seconds. The report description says how much was cut. Cutting
needs a full `ffmpeg` on the PATH; without it, the Node server uploads the video uncut and says so in the description.

The video shows what is on screen: password fields show dots, but other typed text and notes are visible. Do not type
real secrets into a session.

For an E2E session in the native MCP server, pass `saveTest: true` to `finish` to attach the browser steps
and assertions to the report. Check `testCase.status` in the response. If a temporary error returns
`save_failed`, repeat the same `finish` call while the session is open. Open the report in Zapp Desktop and
choose **Repeat test** to run the case locally. Desktop prompts for values used by `fill` and uses the
original target origin.

### Guides: a Tango-style walkthrough

`start_session({ url, title, mode: "guide" })` records a guide instead of a video. Every `navigate`, `click`, `fill`,
`press` and `select` becomes a step: a screenshot (a click, fill or select is captured before the action, with the
target circled), an automatic title such as `Click "Save"`, and the description from the `note` before it. A `note`
with no action after it is a text-only step. `finish({ summary })` uploads the screenshots as a Zapp screenshot report
and returns `url` (the report) and `notesUrl` (the notes, with up to 100 steps), which people can reorder, blur,
annotate, crop, export and share. A guide needs no `ffmpeg`. Typed text can show in later screenshots, so type only
test values. The `skills/zapp-guide` skill tells an agent how to use this.

### 2b. Tests: the reporter

```sh
bun add -d @usezapp/playwright
```

`playwright.config.ts`:

```ts
export default defineConfig({
  reporter: [['@usezapp/playwright/reporter']],
})
```

In specs, import `test` and `expect` from `@usezapp/playwright`:

```ts
import { test, expect } from '@usezapp/playwright'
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

## Repeat a saved test in CI

Export the report's saved test with a signed-in Zapp session and the report workspace selected. The export is for
reviewed test definitions. Keep fill values in CI secrets and review URLs, selectors, and assertions before adding the
file to the repository.

```sh
node src/cli.js export-test "$REPORT_ID" --output checkout-test.json
bun run build:native
node src/cli.js repeat checkout-test.json --target-origin "$CANDIDATE_ORIGIN"
```

Install Chrome or Chromium on the runner. Copy the native binary build to the runner or point
`ZAPP_BROWSER_BIN` at it. Set `ZAPP_REPEAT_INPUTS` to a JSON object mapping each `input-N` in the saved steps to
its string value. The runner prints a JSON verdict with numeric execution metadata and exits nonzero unless the test
passed. Point the command at the test deployment for the commit under review. A Playwright CI job can run it as a
separate step or invoke the same command from a spec.

## Shadow Replay as a GitHub PR check

The [Desktop checkout](https://github.com/usezapp/zapp-desktop) contains the headless Shadow runner. It uses the
workspace reproduction, recorded responses, pinned baseline version and ignore rules, and the same evidence
sanitization as Desktop. Run it from that checkout once the candidate API is ready.

```sh
bun install --frozen-lockfile
bun run src/ci/shadow.ts
```

| Input | Value |
| --- | --- |
| `ZAPP_URL` | Origin of the Zapp Manager API |
| `ZAPP_TOKEN` | Fresh bearer session for the automation user whose active workspace owns the reproduction |
| `ZAPP_WORKSPACE` | ID of that workspace |
| `ZAPP_SHADOW_REPRODUCTION` | Saved reproduction ID |
| `ZAPP_SHADOW_BASELINE_VERSION` | Expected current workspace baseline version |
| `ZAPP_SHADOW_TARGET_ORIGIN` | Isolated API deployment for this PR, with no path |
| `ZAPP_SHADOW_HEADERS` | Optional JSON object of header overrides for the candidate, stored as a secret |
| `ZAPP_COMMIT_SHA` | Full SHA of the tested PR head or push |

Renew the Zapp session for the job. A capture-only PAT can upload Playwright reports and lacks access to read the
reproduction or publish Shadow verification. Use test data and explicit candidate credentials for replayed requests.
The script prints the verdict and the workspace evidence link. A changed response, incomplete comparison, failed
publication, or superseded baseline fails CI.

Call the [reusable verification workflow](.github/workflows/verify.yml) after your pipeline brings up the exact PR
deployment. The saved browser test comes from the PR base commit. Provide reviewed SHA pins for the tooling
repositories and a token with read access to those repositories. The App private key is used in the separate
[check publishing job](.github/workflows/verification-check.yml).

```yaml
verify:
  needs: [preview]
  uses: usezapp/zapp-playwright/.github/workflows/verify.yml@main
  with:
    repeat-ref: ${{ vars.ZAPP_REPEAT_REF }}
    shadow-ref: ${{ vars.ZAPP_SHADOW_REF }}
    test-file: tests/zapp/checkout.json
    web-origin: ${{ needs.preview.outputs.web-origin }}
    candidate-api-origin: ${{ needs.preview.outputs.api-origin }}
    zapp-api-origin: ${{ vars.ZAPP_API_ORIGIN }}
    zapp-public-origin: ${{ vars.ZAPP_PUBLIC_ORIGIN }}
    workspace: ${{ vars.ZAPP_WORKSPACE }}
    reproduction: ${{ vars.ZAPP_SHADOW_REPRODUCTION }}
    baseline-version: ${{ fromJSON(vars.ZAPP_SHADOW_BASELINE_VERSION) }}
    app-client-id: ${{ vars.ZAPP_GITHUB_APP_CLIENT_ID }}
  secrets:
    tooling-read-token: ${{ secrets.ZAPP_TOOLING_READ_TOKEN }}
    zapp-session: ${{ secrets.ZAPP_CI_SESSION }}
    repeat-inputs: ${{ secrets.ZAPP_REPEAT_INPUTS }}
    shadow-headers: ${{ secrets.ZAPP_SHADOW_HEADERS }}
    app-private-key: ${{ secrets.ZAPP_GITHUB_APP_PRIVATE_KEY }}
```

Install the GitHub App on the target repository with **Checks → Read and write** and run the verification once.
Then select **Zapp / Verify** from that app as a required check in the target repository's ruleset. Maintain the
caller workflow on a protected ref and use the tested branch's exact candidate deployment. Give work from forks a
separate unprivileged workflow when needed.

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
