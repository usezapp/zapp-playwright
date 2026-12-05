export const DEFAULT_URL: string
export const SCOPE: string

export interface Workspace {
  id: string
  name: string
  role?: string
}

export interface Credentials {
  origin: string
  access_token: string
  refresh_token?: string
  /** Epoch milliseconds. */
  expires_at: number
  token_endpoint: string
  workspace: { id: string; name: string }
  email?: string
  /** OAuth client ids by origin. */
  clients: Record<string, string>
}

export interface LoginOptions {
  url?: string
  workspace?: string
  open?: (url: string) => void
  choose?: (items: Workspace[]) => Promise<Workspace>
  log?: (line: string) => void
  timeoutMs?: number
}

export function pkce(): { verifier: string; challenge: string }
export function credentialsPath(): string
export function loadCredentials(): Promise<Partial<Credentials>>
export function saveCredentials(data: Partial<Credentials>): Promise<void>
export function login(options?: LoginOptions): Promise<Credentials>
export function logout(): Promise<void>
export function setWorkspace(id?: string): Promise<{ items: Workspace[]; current?: string }>
/** The stored sign-in with a valid access token (refreshed when needed), or null. */
export function fresh(): Promise<Credentials | null>
/** Options and `ZAPP_URL`, `ZAPP_TOKEN`, `ZAPP_WORKSPACE` override the stored sign-in. Missing parts are undefined. */
export function resolveConfig(options?: { url?: string; token?: string; workspace?: string }): Promise<{ url?: string; token?: string; workspace?: string }>
export function requireConfig<T extends { url?: string; token?: string; workspace?: string }>(config: T): Required<T>
