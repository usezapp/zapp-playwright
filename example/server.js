// A tiny app for the example: one page, one JSON endpoint.
import { createServer } from 'node:http'

const page = `<!doctype html>
<title>Zapp demo</title>
<h1>Orders</h1>
<button data-testid="load">Load orders</button>
<ul data-testid="orders"></ul>
<script>
  document.querySelector('[data-testid=load]').addEventListener('click', async () => {
    console.log('loading orders')
    const { orders } = await (await fetch('/api/orders')).json()
    document.querySelector('[data-testid=orders]').innerHTML = orders.map((o) => '<li>' + o + '</li>').join('')
  })
</script>`

createServer((request, response) => {
  if (request.url === '/api/orders') {
    response.setHeader('Content-Type', 'application/json')
    return response.end(JSON.stringify({ orders: ['#1001 Coffee beans', '#1002 Grinder'] }))
  }
  response.setHeader('Content-Type', 'text/html')
  response.end(page)
}).listen(Number(process.env.PORT) || 4173)
