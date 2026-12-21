---
name: zapp-guide
description: Use when asked to document a flow as a step-by-step guide, tutorial, how-to or walkthrough of a web app (like a Tango guide). Drives a real browser, takes a screenshot with a click highlight for every step, and leaves Zapp notes the person can edit, blur, annotate and share. For proving a change with a video and a verdict, use zapp-proof instead.
---

# Make a step-by-step guide with Zapp

The result is a Zapp report of screenshots plus notes: numbered steps, each with a title, a description, a
screenshot and a red circle on what was clicked. The person opens the notes link, tidies it up (reorder, blur
sensitive areas, draw arrows, crop, export to PDF, Markdown or HTML) and shares it.

Use the `zapp-playwright` MCP tools: `start_session`, `navigate`, `click`, `fill`, `press`, `select`, `note`,
`expect`, `finish`. A guide needs no ffmpeg.

## Steps

1. Know the flow before you start. If the app needs a sign-in, ask the person for a test account that is safe to
   show; never use a real person's data.
2. `start_session({ url, title, mode: "guide" })`. The title is the name of the guide, for example
   `How to create an invoice`. It becomes step 1 (`Go to host/path`).
3. For each part of the flow, call `note({ text, title? })` first, then act:
   - `note.text` is the description the reader sees under the step: one sentence on what and why.
   - `note.title` replaces the automatic title (`Click "Save"`, `Type in "Email"`, `Go to host/path`). Set it when
     the automatic one is not what a reader would say, for example `Open the billing page`.
   - Then `click`, `fill`, `select`, `press` or `navigate`. Each one adds one step with a screenshot. A click, fill or
     select is captured before the action, with the target circled; a navigation or key press after it.
4. Pick targets cheaply: `{ testId }`, then `{ role, name }` with the exact label. Call `snapshot()` only when you
   cannot tell the target from the source.
5. A `note` with no action after it becomes a text-only step: use it for a warning, a tip or a pause such as
   `Wait for the export to finish`.
6. `expect` is optional in a guide. It is recorded on the report timeline but is not a step.
7. At most 100 steps. Keep a guide short: a reader wants 5 to 15 steps. Skip clicks that only dismiss a banner.
8. `finish({ summary })`. The summary is the description of the report. It returns `url` (the report) and
   `notesUrl` (the guide). Give the person `notesUrl` first.

## Do not put secrets in a guide

- Screenshots show what is on the page. `fill` takes its screenshot before the text is typed, but the next step
  can show the field filled. Type only test values.
- Do not open pages with real customer data. If a screenshot may contain some, tell the person which steps to blur
  in the notes editor (Hide areas, with Blur, and "Same area on every screenshot" for a repeated area).

## Afterwards

Tell the person what they can do in the notes link: edit titles and descriptions, drag steps, add arrows, boxes and
text, crop, blur, combine steps, add a text step, and use "Capture more steps" with the Zapp extension to add steps
later. Do not edit the notes yourself.

If a tool says you are not signed in, tell the user to run `npx @usezapp/playwright login`; do not look for tokens.
On a mistake you cannot recover from, `cancel()` and start again.

## Reading a guide someone shared

Given a Zapp report link of a guide, call `get_report({ url })` and `get_frame({ url, atMs })`. The notes themselves
are for people: open `notesUrl` in a browser.
