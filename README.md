# @zapp/playwright

Record Playwright tests as Zapp reports. Each test uploads a video with its steps, assertions (pass or fail),
console and network on one timeline, and prints one line:

```
PASS  loads the orders list  https://zapp.example/s/6750…
FAIL  shows the receipt  https://zapp.example/s/6751…
      Timed out 5000ms waiting for expect(locator).toBeVisible()
```

It is made for coding agents: the agent writes a spec, runs it and reads that line. It does not need to read
the page, so a proof costs a few tokens. The reviewer opens the link and watches what happened.

## Setup

Requires `@playwright/test` 1.59 or newer (the Screencast API) and a Zapp server with personal access token
scopes.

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

Create a token with the `capture` scope while signed in to Zapp (`POST /api/v1/tokens` with
`{"name":"CI agent","scopes":["capture"]}`), then set:

| Variable | Value |
| --- | --- |
| `ZAPP_URL` | The Zapp server, for example `https://api.zapp.example` |
| `ZAPP_TOKEN` | The `zk_…` token |
| `ZAPP_WORKSPACE` | The workspace id the reports go to |

Without them the tests still run and print their verdict, but nothing is uploaded.

## What is recorded

- Video of the page (`page.screencast`), with clicks and fills marked.
- Every `test.step`, Playwright call and `expect`, with the runner's pass or fail.
- Console messages and page errors.
- Network requests with headers, JSON bodies and timing (Chromium only).
- The spec file and line, the commit (`GITHUB_SHA` or `ZAPP_COMMIT`), browser, OS and viewport.

Credential headers, cookies and token-like fields are redacted before upload, and the server redacts again.

## For agents

`skills/zapp-proof/SKILL.md` tells a coding agent how to prove a change: selectors from the source code it
wrote, no page snapshots, and the link in the pull request. Copy it into your agent's skills folder.

## Example

```sh
bun install
bunx playwright install chromium
ZAPP_URL=… ZAPP_TOKEN=… ZAPP_WORKSPACE=… bun run example
```

## Tests

```sh
bun run test
```
