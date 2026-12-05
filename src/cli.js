#!/usr/bin/env node
// zapp-playwright: sign in to Zapp and run the MCP server for coding agents.

import { parseArgs } from 'node:util'
import { DEFAULT_URL, credentialsPath, fresh, login, logout, setWorkspace } from './auth.js'

const HELP = `zapp-playwright <command>

  login [--url <origin>] [--workspace <id>]   Sign in with your Zapp account in the browser (default ${DEFAULT_URL})
  logout                                      Forget the stored sign-in
  whoami                                      Show who and where you are signed in
  workspace [id]                              List your workspaces, or switch to one
  mcp                                         Run the MCP server (stdio) so an agent can record proof sessions

ZAPP_URL, ZAPP_TOKEN and ZAPP_WORKSPACE override the stored sign-in (for CI).`

async function main([command, ...rest]) {
  const { values, positionals } = parseArgs({
    args: rest, allowPositionals: true,
    options: { url: { type: 'string' }, workspace: { type: 'string' } },
  })
  switch (command) {
    case 'login': {
      const credentials = await login({ url: values.url, workspace: values.workspace })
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
        console.log(process.env.ZAPP_TOKEN ? `Using ZAPP_TOKEN for ${process.env.ZAPP_URL}, workspace ${process.env.ZAPP_WORKSPACE}.` : 'Not signed in. Run `npx @zapp/playwright login`.')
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
    case 'mcp': {
      const { serve } = await import('./mcp.js')
      return serve()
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
