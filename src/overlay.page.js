(command) => {
  const KEY = Symbol.for('zapp.overlay')
  const FONT = '-apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Helvetica, Arial, sans-serif'
  const { kind, state } = command
  const make = (parent, css, tag = 'div') => {
    const element = document.createElement(tag)
    element.style.cssText = css
    parent.append(element)
    return element
  }
  const build = () => {
    const host = document.createElement('zapp-overlay')
    host.setAttribute('aria-hidden', 'true')
    host.style.cssText = 'all: initial; position: fixed; inset: 0; width: 100vw; height: 100vh; max-width: none; max-height: none; margin: 0; padding: 0; border: 0; background: transparent; overflow: hidden; pointer-events: none; z-index: 2147483647; display: block'
    const root = host.attachShadow({ mode: 'closed' })
    const layer = make(root, `position: absolute; inset: 0; pointer-events: none; font-family: ${FONT}; line-height: 1.4; letter-spacing: normal; text-align: left`)
    const marks = make(layer, 'position: absolute; inset: 0')
    const caption = make(layer, 'position: absolute; left: 50%; transform: translateX(-50%); max-width: 76%; padding: 10px 18px; border-radius: 10px; background: rgba(17, 17, 20, .88); color: #fff; font-size: 20px; font-weight: 500; text-align: center; overflow-wrap: anywhere; box-shadow: 0 0 0 1.5px rgba(255, 255, 255, .45), 0 4px 14px rgba(0, 0, 0, .35); display: none')
    const cursor = make(layer, 'position: absolute; left: 0; top: 0; width: 30px; height: 40px; filter: drop-shadow(0 2px 3px rgba(0, 0, 0, .45))')
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg')
    svg.setAttribute('viewBox', '0 0 18 24')
    svg.style.cssText = 'display: block; width: 30px; height: 40px; overflow: visible'
    const path = document.createElementNS('http://www.w3.org/2000/svg', 'path')
    path.setAttribute('d', 'M1 1 L1 19 L5.6 14.8 L8.8 21.8 L12 20.4 L8.9 13.6 L15 13.2 Z')
    path.setAttribute('fill', '#111114')
    path.setAttribute('stroke', '#ffffff')
    path.setAttribute('stroke-width', '1.5')
    path.setAttribute('stroke-linejoin', 'round')
    svg.append(path)
    cursor.append(svg)
    document.documentElement.append(host)
    const made = { host, layer, marks, caption, cursor }
    Object.defineProperty(window, KEY, { value: made, configurable: true })
    return made
  }
  let ui = window[KEY]
  if (!ui?.host.isConnected) ui = build()

  if (ui.host.showPopover) {
    if (!ui.host.popover) ui.host.popover = 'manual'
    const open = ui.host.matches(':popover-open')
    const covered = [...document.querySelectorAll(':modal, :popover-open')].some((element) => element !== ui.host)
    if (open && covered) ui.host.hidePopover()
    if (!open || covered) ui.host.showPopover()
  }

  if (kind === 'hide' || kind === 'show') {
    ui.layer.style.visibility = kind === 'hide' ? 'hidden' : 'visible'
    return {}
  }

  const at = ({ x, y }) => `translate(${x - 1.7}px, ${y - 1.7}px)`
  const box = command.box && (() => {
    const left = Math.max(3, command.box.x - 4)
    const top = Math.max(3, command.box.y - 4)
    const right = Math.min(innerWidth - 3, command.box.x + command.box.width + 4)
    const bottom = Math.min(innerHeight - 3, command.box.y + command.box.height + 4)
    return right > left && bottom > top ? { left, top, width: right - left, height: bottom - top, bottom } : null
  })()

  ui.cursor.style.transform = at(state)
  ui.caption.textContent = state.caption
  ui.caption.style.display = state.caption && kind !== 'card' ? 'block' : 'none'
  const low = box ? box.bottom > innerHeight - 130 && box.top > 130 : state.y > innerHeight - 130
  ui.caption.style.top = low ? '28px' : 'auto'
  ui.caption.style.bottom = low ? 'auto' : '28px'
  if (kind !== 'click' && kind !== 'type') ui.marks.replaceChildren()

  const outline = (color, fill) => {
    if (!box) return
    const mark = make(ui.marks, `position: absolute; box-sizing: border-box; left: ${box.left}px; top: ${box.top}px; width: ${box.width}px; height: ${box.height}px; border: 3px solid ${color}; border-radius: 8px; background: ${fill}`)
    mark.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 180, delay: command.delay ?? 0, fill: 'backwards' })
  }
  const badge = (text, color) => {
    const tag = make(ui.marks, `position: absolute; max-width: 60%; padding: 6px 12px; border-radius: 8px; background: ${color}; color: #fff; font-size: 17px; font-weight: 600; overflow-wrap: anywhere; box-shadow: 0 0 0 1.5px rgba(255, 255, 255, .45), 0 2px 8px rgba(0, 0, 0, .3)`)
    tag.textContent = text
    if (!box) {
      tag.style.left = '50%'
      tag.style.top = low && state.caption ? '96px' : '28px'
      tag.style.transform = 'translateX(-50%)'
      return
    }
    const { width, height } = tag.getBoundingClientRect()
    const top = box.top - height - 8 >= 4 ? box.top - height - 8 : Math.min(box.bottom + 8, innerHeight - height - 8)
    tag.style.left = `${Math.max(4, Math.min(box.left, innerWidth - width - 8))}px`
    tag.style.top = `${top}px`
  }

  if (kind === 'move') {
    ui.cursor.animate([{ transform: at(command.from) }, { transform: at(state) }], { duration: command.delay, easing: 'cubic-bezier(.4, 0, .2, 1)' })
    outline('#2f6bff', 'rgba(47, 107, 255, .10)')
    const field = document.elementFromPoint(state.x, state.y)
    return { typable: field instanceof HTMLTextAreaElement || (field instanceof HTMLInputElement && ['text', 'search', 'email', 'url', 'tel'].includes(field.type)) }
  }
  if (kind === 'click') {
    const ring = make(ui.marks, `position: absolute; box-sizing: border-box; left: ${state.x - 26}px; top: ${state.y - 26}px; width: 52px; height: 52px; border: 4px solid #2f6bff; border-radius: 50%; background: rgba(47, 107, 255, .25)`)
    ring.animate([{ transform: 'scale(.2)', opacity: 1 }, { transform: 'scale(1.3)', opacity: 0 }], { duration: 400, easing: 'ease-out', fill: 'forwards' })
  }
  if (kind === 'type' && box) {
    const field = document.elementFromPoint(state.x, state.y)
    const style = field && getComputedStyle(field)
    let color = 'rgba(0, 0, 0, 0)'
    for (let element = field; element && /^(transparent|rgba\(.*, 0\))$/.test(color); element = element.parentElement) color = getComputedStyle(element).backgroundColor
    if (/^(transparent|rgba\(.*, 0\))$/.test(color)) color = '#fff'
    const tall = field instanceof HTMLTextAreaElement
    const text = make(ui.marks, `position: absolute; box-sizing: border-box; left: ${command.box.x + 2}px; top: ${command.box.y + 2}px; width: ${Math.max(0, command.box.width - 4)}px; height: ${Math.max(0, command.box.height - 4)}px; overflow: hidden; border-radius: 5px; background: ${color}`)
    const line = make(text, `${tall ? 'white-space: pre-wrap; padding: 6px 10px' : 'white-space: pre; padding: 0 10px; position: absolute; top: 50%; transform: translateY(-50%)'}`)
    if (style) {
      line.style.font = style.font
      line.style.color = style.color
      line.style.paddingLeft = style.paddingLeft
    }
    const letters = [...command.text]
    letters.forEach((letter, index) => {
      const span = make(line, '', 'span')
      span.textContent = letter
      span.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 1, delay: command.delay * index / letters.length, fill: 'both' })
    })
  }
  if (kind === 'label') badge(command.text, '#111114')
  if (kind === 'check') {
    const color = command.pass ? '#13833f' : '#c62828'
    outline(color, command.pass ? 'rgba(19, 131, 63, .12)' : 'rgba(198, 40, 40, .12)')
    badge(`${command.pass ? '✓' : '✗'} ${command.text}`, color)
  }
  if (kind === 'card') {
    const shade = make(ui.marks, 'position: absolute; inset: 0; display: flex; align-items: center; justify-content: center; background: rgba(10, 10, 14, .55)')
    const card = make(shade, 'box-sizing: border-box; max-width: 70%; padding: 28px 36px; border-radius: 16px; background: #fff; color: #111114; text-align: center; box-shadow: 0 12px 40px rgba(0, 0, 0, .35)')
    make(card, `font-size: 34px; font-weight: 800; color: ${command.pass ? '#13833f' : '#c62828'}`).textContent = command.pass ? '✓ PASS' : '✗ FAIL'
    make(card, 'margin-top: 8px; font-size: 21px; font-weight: 600; overflow-wrap: anywhere').textContent = command.title
    make(card, 'margin-top: 8px; font-size: 18px; overflow-wrap: anywhere').textContent = command.text
    make(card, 'margin-top: 14px; font-size: 16px; color: #55555f').textContent = command.counts
    shade.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 250 })
  }
  ui.cursor.style.display = kind === 'card' ? 'none' : 'block'
  return {}
}
