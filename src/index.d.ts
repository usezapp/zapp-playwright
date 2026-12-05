import type { Locator, Page } from '@playwright/test'

/** Playwright's `test`, with the page recorded as video, console and network for the Zapp reporter. */
export const test: typeof import('@playwright/test').test
export const expect: typeof import('@playwright/test').expect

/** Asserts that `locator` shows `text`, then drags the mouse across that text so the video points at it. */
export function showText(page: Page, locator: Locator, text: string): Promise<void>
