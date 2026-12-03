---
name: zapp-proof
description: Use after finishing a UI change, to prove it works with a recorded Playwright test uploaded to Zapp, and put the Zapp link in the pull request.
---

# Prove a UI change with Zapp

The proof is a Playwright test run. The runner records the video, console, network and every assertion, and
uploads them to Zapp. You never look at the page: you read one line per test.

## Rules

- **Do not read the DOM.** No page snapshots, screenshots, `page.content()`, accessibility trees, or files
  under `test-results/` or `playwright-report/`. Those cost many tokens and are not needed.
- **Write selectors from the source code you changed.** Prefer `getByTestId`. If the element you need has no
  `data-testid`, add one in the component, then use it. Next, use `getByRole` with the exact label from the
  source.
- **Assert the outcome the change is for**, not only that a page loaded. The reviewer sees each `expect` with
  pass or fail on the timeline, so name steps with `test.step('…')` in plain words.
- Import `test` and `expect` from `@zapp/playwright`, not from `@playwright/test`.

## Steps

1. Write or update one spec for the flow you changed, using `test.step` for each part of the flow.
2. Run only that spec: `bunx playwright test path/to/flow.spec.ts`. `ZAPP_URL`, `ZAPP_TOKEN` and
   `ZAPP_WORKSPACE` must be set.
3. Read the output line: `PASS <test> <link>` or `FAIL <test> <link>` with the first error lines.
4. On `FAIL`, fix the code or the selector **from the source and the error text only**. Stop after 3 failed
   runs and report the failure with its link, rather than weakening the assertions.
5. Put the Zapp link and the verdict at the top of the pull request description.

Never change an assertion only to make it pass. If the expected behaviour was wrong, say so in the PR.
