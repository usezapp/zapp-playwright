---
name: zapp-proof
description: Use after finishing a UI change, to prove it works in a real browser and leave a Zapp report (video, steps, console, network), then put the Zapp link in the pull request. Uses the zapp-browser MCP tools when available, else a recorded Playwright test.
---

# Prove a UI change with Zapp

The proof is a Zapp report: a video of the flow with every step, assertion, console message and network request on
one timeline. A reviewer opens the link and watches it.

## With the `zapp-browser` MCP tools

Use this path when the tools `start_session`, `click`, `expect`, `finish` and the others are available.

1. Start the app, then `start_session({ url, title })`. The title says what is being proven.
2. Before each step that is not obvious, `note({ text })` with the reason. It is shown as a caption in the video, so
   keep it to one short sentence. Then act: `navigate`, `click`, `fill`, `press`, `select`.
3. Pick targets cheaply. Prefer `{ testId }` from the source you changed (add a `data-testid` if the element has
   none), then `{ role, name }` with the exact label from the source. Call `snapshot()` only when you cannot tell
   the target from the source; it returns a trimmed tree. Do not take screenshots unless the tree is not enough.
4. Assert the outcome the change is for, not only that a page loaded: `expect({ target, visible })`,
   `expect({ target, text })` or `expect({ url })`. Each is recorded with pass or fail.
5. Never type real secrets with `fill`. The video shows typed text, except in password fields.
6. On a clean E2E session, use `finish({ verdict, summary, saveTest: true })` when the native tool advertises
   `saveTest`. Use `fail` if an expectation that matters failed, and say what failed in the summary. Run a fresh
   session to save the final sequence if the exploratory run had a failed browser action. Repeat the same
   `finish` call on a transient `save_failed` response to attach the case to the existing report.
7. Put the returned `url` and the verdict at the top of the pull request description.

The tools drive the user's own Chrome and need `ffmpeg` on the PATH. If `start_session` says ffmpeg is missing, tell
the user the install command it prints; do not install it yourself. `target` with `{ selector }` is CSS only.

If a tool says you are not signed in, tell the user to run `npx @usezapp/playwright login`; do not look for tokens.
On a mistake you cannot recover from, `cancel()` and start again. Stop after 3 failed sessions and report the
failure with its link.

## Reading a report someone shared

Given a Zapp report link, do not open a browser. Call `get_report({ url })` first, then `get_console_logs`,
`get_network_requests` (with `failedOnly`) and `get_network_request` for headers and bodies, and `get_actions` for the
steps. Public and link-shared reports need no sign-in; for a private report, or for `get_user_steps`,
`get_report_chapters`, `list_screens` and `get_screen_at`, call `login` first. `get_frame({ url, atMs })` shows the
recording at a time (use the times from the other tools); it needs `ffmpeg` on the user's machine.

## Without the MCP tools: a Playwright spec

The runner records the video, console, network and every assertion, and uploads them to Zapp. You read one line
per test.

- **Do not read the DOM.** No page snapshots, screenshots, `page.content()`, accessibility trees, or files under
  `test-results/` or `playwright-report/`.
- **Write selectors from the source code you changed.** Prefer `getByTestId`. If the element has no
  `data-testid`, add one in the component, then use it. Next, use `getByRole` with the exact label from the source.
- **Assert the outcome the change is for.** Name steps with `test.step('…')` in plain words.
- Import `test` and `expect` from `@usezapp/playwright`, not from `@playwright/test`.

1. Write or update one spec for the flow you changed, using `test.step` for each part of the flow.
2. Run only that spec: `bunx playwright test path/to/flow.spec.ts`. The user must have run
   `npx @usezapp/playwright login`, or `ZAPP_URL`, `ZAPP_TOKEN` and `ZAPP_WORKSPACE` must be set.
3. Read the output line: `PASS <test> <link>` or `FAIL <test> <link>` with the first error lines.
4. On `FAIL`, fix the code or the selector **from the source and the error text only**. Stop after 3 failed
   runs and report the failure with its link, rather than weakening the assertions.
5. Put the Zapp link and the verdict at the top of the pull request description.

Never change an assertion only to make it pass. If the expected behaviour was wrong, say so in the PR.
