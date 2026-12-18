import type { Readable, Writable } from 'node:stream'

export interface McpOptions {
  /** Where the upload config comes from. Default: `resolveConfig` from `@usezapp/playwright/auth`. */
  getConfig?: () => Promise<{ url?: string; token?: string; workspace?: string }>
  /** Uploads a finished recording and returns the share URL. Default: the Zapp upload. */
  upload?: (config: { url: string; token: string; workspace: string }, report: Record<string, unknown>) => Promise<string>
  launchBrowser?: (options: { viewport: { width: number; height: number } }) => Promise<unknown>
}

export interface Mcp {
  handle(message: unknown): Promise<unknown | undefined>
  close(): Promise<unknown>
}

export function createMcp(options?: McpOptions): Mcp
/** Serves MCP over stdio until the input closes. */
export function serve(options?: { input?: Readable; output?: Writable; mcp?: Mcp }): Promise<void>
