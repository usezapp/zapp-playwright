#!/usr/bin/env node
// zapp-playwright: sign in to Zapp and run the MCP server for coding agents.

import { spawn, spawnSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { parseArgs } from 'node:util'
import { DEFAULT_URL, credentialsPath, fresh, login, logout, setWorkspace } from './auth.js'
import { exportTest, repeatTest } from './repeat.js'

// The Rust MCP server: ZAPP_BROWSER_BIN, else the release build next to this package. ponytail: add a prebuilt
// per-platform path here when the release pipeline ships binaries.
function nativeBinary() {
  const exe = process.platform === 'win32' ? 'zapp-browser.exe' : 'zapp-browser'
  const built = fileURLToPath(new URL(`../native/zapp-browser/target/release/${exe}`, import.meta.url))
  return [process.env.ZAPP_BROWSER_BIN, built].find((path) => path && existsSync(path))
}

const HELP = `zapp-playwright <command>

  login [--url <origin>] [--workspace <id>]   Sign in with your Zapp account in the browser (default ${DEFAULT_URL})
  logout                                      Forget the stored sign-in
  whoami                                      Show who and where you are signed in
  workspace [id]                              List your workspaces, or switch to one
  mcp                                         Run the MCP server (stdio) so an agent can record proof sessions
                                              (native zapp-browser with your Chrome and ffmpeg when built; else Playwright with your Chrome or Edge)
  mcp --http [--port <n>] [--url <origin>]    Same server over HTTP on 127.0.0.1:7357/mcp, so the agent signs in from its MCP screen
  export-test <report-id> --output <file>      Save a test from your selected Zapp workspace
  repeat <file> [--target-origin <origin>]     Run a saved test headlessly and exit nonzero unless it passes

ZAPP_URL, ZAPP_TOKEN and ZAPP_WORKSPACE override the stored sign-in.
ZAPP_REPEAT_INPUTS holds the JSON object of parameter values for repeat.`

async function main([command, ...rest]) {
  const { values, positionals } = parseArgs({
    args: rest, allowPositionals: true,
    options: {
      url: { type: 'string' },
      workspace: { type: 'string' },
      output: { type: 'string' },
      'target-origin': { type: 'string' },
      http: { type: 'boolean' },
      port: { type: 'string' },
    },
  })
  switch (command) {
    case 'login': {
      const credentials = await login({ url: values.url, workspace: values.workspace, ...(process.stdin.isTTY ? {} : { choose: async (items) => items[0] }) })
      console.log(`Signed in to ${credentials.origin}, workspace ${credentials.workspace.name} (${credentials.workspace.id}).`)
      return
    }
    case 'logout':
      await logout()
      console.log(`Signed out (${credentialsPath()} cleared).`)
      return
    case 'whoami': {
      const credentials = await fresh()
      if (!credentials) {
        console.log(process.env.ZAPP_TOKEN ? `Using ZAPP_TOKEN for ${process.env.ZAPP_URL}, workspace ${process.env.ZAPP_WORKSPACE}.` : 'Not signed in. Run `bunx @usezapp/playwright login`.')
        return
      }
      console.log(`Origin:    ${credentials.origin}`)
      if (credentials.email) console.log(`Email:     ${credentials.email}`)
      console.log(`Workspace: ${credentials.workspace?.name} (${credentials.workspace?.id})`)
      if (process.env.ZAPP_TOKEN) console.log('ZAPP_TOKEN is set and overrides this sign-in.')
      return
    }
    case 'workspace': {
      const { items, current } = await setWorkspace(positionals[0])
      if (positionals[0]) console.log(`Workspace is now ${positionals[0]}.`)
      else for (const item of items) console.log(`${item.id === current ? '*' : ' '} ${item.id}  ${item.name}  (${item.role})`)
      return
    }
    case 'export-test': {
      if (positionals.length !== 1 || !values.output) {
        throw new Error('Use export-test <report-id> --output <file>.')
      }
      await exportTest(positionals[0], values.output, { url: values.url })
      console.log('Saved test exported.')
      return
    }
    case 'repeat': {
      if (positionals.length !== 1) throw new Error('Use repeat <file> [--target-origin <origin>].')
      const binary = nativeBinary()
      if (!binary) throw new Error('Build zapp-browser with bun run build:native or set ZAPP_BROWSER_BIN.')
      const result = await repeatTest(binary, positionals[0], values['target-origin'])
      console.log(JSON.stringify(result))
      if (result.status !== 'passed') process.exitCode = 1
      return
    }
    case 'mcp': {
      if (values.http) {
        const { startHttp, DEFAULT_PORT } = await import('./http.js')
        const server = await startHttp({ url: values.url, port: values.port ? Number(values.port) : DEFAULT_PORT })
        for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.on(signal, () => server.close().then(() => process.exit(0)))
        return
      }
      const binary = nativeBinary()
      const fallback = async (why) => {
        console.error(`zapp-playwright: ${why}; using the Playwright-based MCP server, which drives your Chrome or Edge and needs Playwright's ffmpeg (bunx playwright-core install ffmpeg)`)
        const { serve } = await import('./mcp.js')
        return serve()
      }
      if (!binary) return fallback('native zapp-browser not found (build it with `bun run build:native`, or set ZAPP_BROWSER_BIN)')
      // The native server records through ffmpeg: without it, the Node server is the one that can work.
      if (spawnSync('ffmpeg', ['-version'], { stdio: 'ignore' }).status !== 0) return fallback('ffmpeg is not on the PATH, which native zapp-browser needs')
      const child = spawn(binary, [], { stdio: 'inherit', env: { ...process.env, ZAPP_CLI: fileURLToPath(import.meta.url), ZAPP_NODE: process.execPath } })
      // A signal to this process reaches the child, so it can close Chrome and ffmpeg before it exits.
      for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.on(signal, () => child.kill(signal))
      return new Promise((resolve) => {
        child.on('error', (error) => resolve(fallback(`could not run ${binary} (${error.message})`)))
        child.on('exit', (code, signal) => process.exit(code ?? (signal ? 1 : 0)))
      })
    }
    default:
      console.log(HELP)
      if (command && command !== 'help' && command !== '--help') process.exitCode = 1
  }
}

main(process.argv.slice(2)).catch((error) => {
  console.error(`zapp-playwright: ${error.message}`)
  process.exit(1)
})
