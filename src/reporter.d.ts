import type { FullResult, Reporter, TestCase, TestResult, TestStep } from '@playwright/test/reporter'

export interface ZappReporterOptions {
  /** The Zapp server. Default: `ZAPP_URL`, else the sign-in from `zapp-playwright login`. */
  url?: string
  /** A personal access token with the `capture` scope. Default: `ZAPP_TOKEN`, else the stored sign-in. */
  token?: string
  /** The workspace id the reports go to. Default: `ZAPP_WORKSPACE`, else the stored workspace. */
  workspace?: string
}

export interface UploadConfig {
  url: string
  token: string
  workspace: string
}

export interface ZappEvent {
  category: 'console' | 'network' | 'action'
  kind: string
  offsetMs: number
  data: Record<string, unknown>
  details?: Record<string, unknown>
}

export interface UploadReport {
  title: string
  description: string
  environment: Record<string, unknown>
  video: Buffer
  events: ZappEvent[]
  durationMs: number
}

export default class ZappReporter implements Reporter {
  constructor(options?: ZappReporterOptions)
  printsToStdio(): boolean
  onBegin(): void
  onTestEnd(test: TestCase, result: TestResult): void
  onEnd(result?: FullResult): Promise<void>
}

/** Uploads one recording and returns its share URL. */
export function upload(config: UploadConfig, report: UploadReport): Promise<string>
export function actionEvents(steps: TestStep[], startedAt: number): ZappEvent[]
export function networkSummary(events: ZappEvent[]): string
export function verdict(result: TestResult): 'PASS' | 'FAIL'
export function firstLines(text: string, count: number): string
